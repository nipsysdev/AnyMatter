//! Classification ledger: append-only history plus the
//! current-effective pointer per message. Plain functions on
//! `&Connection` — callers supply time so everything stays
//! deterministic and testable without Tauri.

use rusqlite::{params, Connection, OptionalExtension};

#[derive(Clone, Copy)]
pub(crate) enum ClassificationSource {
    Model,
    User,
}

impl ClassificationSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::User => "user",
        }
    }
}

pub(crate) struct EffectiveClassification {
    pub(crate) category: String,
    pub(crate) source: String,
    pub(crate) updated_at_unix_ms: i64,
}

pub(crate) struct ClassificationRecord {
    pub(crate) category: String,
    pub(crate) source: String,
    pub(crate) model_id: Option<String>,
    pub(crate) prompt_version: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) created_at_unix_ms: i64,
}

/// Append one history row and move the effective pointer in a single
/// transaction. Categories come from config — stored as given, only
/// validated non-empty. A Model write never moves a pointer holding
/// a User row: user classifications are authoritative, so the model
/// attempt lands in history and the pointer stays put. A User write
/// updates anything.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_classification(
    conn: &Connection,
    message_id: i64,
    category: &str,
    source: ClassificationSource,
    model_id: Option<&str>,
    prompt_version: Option<&str>,
    confidence: Option<f64>,
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    if category.is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "classification category must be non-empty".to_string(),
        ));
    }
    let model_guard = match source {
        ClassificationSource::User => "",
        ClassificationSource::Model => " WHERE classification_current.source IS NOT 'user'",
    };
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO classifications
           (message_id, category, source, model_id, prompt_version, confidence, created_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            message_id,
            category,
            source.as_str(),
            model_id,
            prompt_version,
            confidence,
            now_unix_ms as i64
        ],
    )?;
    tx.execute(
        &format!(
            "INSERT INTO classification_current (message_id, category, source, updated_at_unix_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(message_id) DO UPDATE SET
               category = excluded.category,
               source = excluded.source,
               updated_at_unix_ms = excluded.updated_at_unix_ms{model_guard}"
        ),
        params![message_id, category, source.as_str(), now_unix_ms as i64],
    )?;
    tx.commit()
}

pub(crate) fn effective_classification(
    conn: &Connection,
    message_id: i64,
) -> rusqlite::Result<Option<EffectiveClassification>> {
    conn.query_row(
        "SELECT category, source, updated_at_unix_ms
         FROM classification_current WHERE message_id = ?1",
        [message_id],
        |row| {
            Ok(EffectiveClassification {
                category: row.get(0)?,
                source: row.get(1)?,
                updated_at_unix_ms: row.get(2)?,
            })
        },
    )
    .optional()
}

/// Full history for one message, oldest first.
pub(crate) fn history(
    conn: &Connection,
    message_id: i64,
) -> rusqlite::Result<Vec<ClassificationRecord>> {
    let mut stmt = conn.prepare(
        "SELECT category, source, model_id, prompt_version, confidence, created_at_unix_ms
         FROM classifications WHERE message_id = ?1
         ORDER BY created_at_unix_ms, id",
    )?;
    let rows = stmt.query_map([message_id], |row| {
        Ok(ClassificationRecord {
            category: row.get(0)?,
            source: row.get(1)?,
            model_id: row.get(2)?,
            prompt_version: row.get(3)?,
            confidence: row.get(4)?,
            created_at_unix_ms: row.get(5)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::schema;
    use crate::store::testutil::scratch;

    const MODEL: ClassificationSource = ClassificationSource::Model;
    const USER: ClassificationSource = ClassificationSource::User;

    #[test]
    fn source_maps_to_db_strings() {
        assert_eq!(MODEL.as_str(), "model");
        assert_eq!(USER.as_str(), "user");
    }

    #[test]
    fn effective_flips_from_model_to_user() {
        let dir = scratch("flip");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            "receipts",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            1_000,
        )
        .unwrap();
        let first = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(first.category, "receipts");
        assert_eq!(first.source, "model");
        assert_eq!(first.updated_at_unix_ms, 1_000);

        set_classification(&conn, 1001, "manual-sort", USER, None, None, None, 2_000).unwrap();
        let second = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(second.category, "manual-sort");
        assert_eq!(second.source, "user");
        assert_eq!(second.updated_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_after_user_leaves_pointer_alone_but_appends_history() {
        let dir = scratch("guard-model-after-user");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, "manual-sort", USER, None, None, None, 1_000).unwrap();
        set_classification(
            &conn,
            1001,
            "receipts",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(effective.category, "manual-sort");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 1_000);
        let rows = history(&conn, 1001).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "receipts");
        assert_eq!(rows[1].source, "model");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_after_model_moves_the_pointer() {
        let dir = scratch("guard-user-after-model");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            "receipts",
            MODEL,
            Some("gemma"),
            None,
            None,
            1_000,
        )
        .unwrap();
        set_classification(&conn, 1001, "manual-sort", USER, None, None, None, 2_000).unwrap();

        let effective = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(effective.category, "manual-sort");
        assert_eq!(effective.source, "user");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_after_model_moves_the_pointer() {
        let dir = scratch("guard-model-after-model");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            "receipts",
            MODEL,
            Some("gemma"),
            None,
            None,
            1_000,
        )
        .unwrap();
        set_classification(
            &conn,
            1001,
            "newsletters",
            MODEL,
            Some("gemma"),
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(effective.category, "newsletters");
        assert_eq!(effective.source, "model");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_after_user_moves_the_pointer() {
        let dir = scratch("guard-user-after-user");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, "manual-sort", USER, None, None, None, 1_000).unwrap();
        set_classification(&conn, 1001, "receipts", USER, None, None, None, 2_000).unwrap();

        let effective = effective_classification(&conn, 1001).unwrap().unwrap();
        assert_eq!(effective.category, "receipts");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_is_oldest_first_with_every_record() {
        let dir = scratch("history");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        set_classification(
            &conn,
            1001,
            "receipts",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            1_000,
        )
        .unwrap();
        set_classification(&conn, 1001, "manual-sort", USER, None, None, None, 2_000).unwrap();

        let rows = history(&conn, 1001).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].category, "receipts");
        assert_eq!(rows[0].source, "model");
        assert_eq!(rows[0].model_id.as_deref(), Some("gemma"));
        assert_eq!(rows[0].prompt_version.as_deref(), Some("v1"));
        assert_eq!(rows[0].confidence, Some(0.8));
        assert_eq!(rows[0].created_at_unix_ms, 1_000);
        assert_eq!(rows[1].category, "manual-sort");
        assert_eq!(rows[1].source, "user");
        assert_eq!(rows[1].model_id, None);
        assert_eq!(rows[1].confidence, None);
        assert_eq!(rows[1].created_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ledger_persists_across_reconnect() {
        let dir = scratch("persist");
        let db = dir.join("anymatter.db");
        let conn = schema::open(&db).unwrap();
        set_classification(&conn, 1001, "receipts", USER, None, None, None, 5_000).unwrap();
        drop(conn);

        let reopened = schema::open(&db).unwrap();
        let effective = effective_classification(&reopened, 1001).unwrap().unwrap();
        assert_eq!(effective.category, "receipts");
        assert_eq!(effective.source, "user");
        assert_eq!(history(&reopened, 1001).unwrap().len(), 1);
        drop(reopened);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_message_has_no_effective_classification() {
        let dir = scratch("unknown");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        assert!(effective_classification(&conn, 4242).unwrap().is_none());
        assert!(history(&conn, 4242).unwrap().is_empty());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_category_is_rejected_without_writing() {
        let dir = scratch("empty-category");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        assert!(set_classification(&conn, 1001, "", MODEL, None, None, None, 1).is_err());
        assert!(effective_classification(&conn, 1001).unwrap().is_none());
        assert!(history(&conn, 1001).unwrap().is_empty());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
