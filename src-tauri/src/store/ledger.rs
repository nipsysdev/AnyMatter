//! Classification ledger: append-only history plus the
//! current-effective pointer per message and kind. Plain functions
//! on `&Connection` — callers supply time so everything stays
//! deterministic and testable without Tauri.
//!
//! Each message carries two independent kinds of classification,
//! `type` and `gesture`, each with its own pointer and history. The
//! category vocabulary per kind is CLOSED (TYPE_CATEGORIES /
//! GESTURE_CATEGORIES) for every source — there is no freeform mode.
//! Source precedence is user > rules > model: a write only moves the
//! pointer when it comes from a source at least as strong as the row
//! the pointer holds; weaker writes still land in history. A type
//! write whose effective pointer ends outside "personal" retires the
//! message's model-sourced gesture pointer in the same transaction —
//! a gesture only rides a personal type; user gestures and the
//! append-only history are never touched.

use rusqlite::{params, Connection, OptionalExtension};

/// The closed type-tag vocabulary. Forever closed — adding an entry
/// is a schema decision, not a config change.
pub(crate) const TYPE_CATEGORIES: [&str; 9] = [
    "newsletter",
    "verification-code",
    "receipt",
    "auto-reply",
    "bounce",
    "notification",
    "mailing-list",
    "calendar",
    "personal",
];

/// The closed gesture-tag vocabulary.
pub(crate) const GESTURE_CATEGORIES: [&str; 3] = ["thank-you", "congratulations", "well-wishes"];

#[derive(Clone, Copy)]
pub(crate) enum ClassificationKind {
    Type,
    Gesture,
}

impl ClassificationKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Gesture => "gesture",
        }
    }

    fn categories(self) -> &'static [&'static str] {
        match self {
            Self::Type => &TYPE_CATEGORIES,
            Self::Gesture => &GESTURE_CATEGORIES,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ClassificationSource {
    Model,
    Rules,
    User,
}

impl ClassificationSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Rules => "rules",
            Self::User => "user",
        }
    }
}

pub(crate) struct EffectiveClassification {
    pub(crate) kind: String,
    pub(crate) category: String,
    pub(crate) source: String,
    pub(crate) updated_at_unix_ms: i64,
}

pub(crate) struct ClassificationRecord {
    pub(crate) kind: String,
    pub(crate) category: String,
    pub(crate) source: String,
    pub(crate) model_id: Option<String>,
    pub(crate) prompt_version: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) created_at_unix_ms: i64,
}

/// Append one history row and move the effective pointer for the
/// given kind in a single transaction — the front door for callers
/// that do not own one; callers mid-transaction call
/// [`set_classification_tx`] directly. The category must be a member
/// of the kind's closed vocabulary — for every source, including
/// User. A write only displaces a pointer holding a row from an
/// equal-or-weaker source (user > rules > model); weaker writes land
/// in history and leave the pointer put.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_classification(
    conn: &Connection,
    message_id: i64,
    kind: ClassificationKind,
    category: &str,
    source: ClassificationSource,
    model_id: Option<&str>,
    prompt_version: Option<&str>,
    confidence: Option<f64>,
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    let tx = conn.unchecked_transaction()?;
    set_classification_tx(
        &tx,
        message_id,
        kind,
        category,
        source,
        model_id,
        prompt_version,
        confidence,
        now_unix_ms,
    )?;
    tx.commit()
}

/// The single guarded-write implementation behind every
/// classification path: one history row plus the pointer upsert
/// with the source's precedence guard, inside the caller's
/// transaction (a `&Transaction` coerces to the `&Connection`
/// taken here — the typefloor sweep and the ingestion hooks call
/// this mid-transaction). The category must be a member of the
/// kind's closed vocabulary; a write only displaces a pointer
/// holding a row from an equal-or-weaker source (user > rules >
/// model). A type write whose effective pointer ends outside
/// "personal" also retires the message's model-sourced gesture
/// pointer in the same transaction — a gesture only rides a
/// personal type, so every path landing a non-personal type
/// (extraction, rules re-sweep, user correction) clears the stale
/// pointer here; user gestures and history rows are never touched.
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_classification_tx(
    conn: &Connection,
    message_id: i64,
    kind: ClassificationKind,
    category: &str,
    source: ClassificationSource,
    model_id: Option<&str>,
    prompt_version: Option<&str>,
    confidence: Option<f64>,
    now_unix_ms: u64,
) -> rusqlite::Result<()> {
    if category.is_empty() || !kind.categories().contains(&category) {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "classification category must be non-empty and inside the closed {} vocabulary",
            kind.as_str()
        )));
    }
    let pointer_guard = match source {
        ClassificationSource::User => "",
        ClassificationSource::Rules => " WHERE classification_current.source IS NOT 'user'",
        ClassificationSource::Model => {
            " WHERE classification_current.source NOT IN ('user','rules')"
        }
    };
    conn.prepare_cached(
        "INSERT INTO classifications
           (message_id, kind, category, source, model_id, prompt_version, confidence, created_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        message_id,
        kind.as_str(),
        category,
        source.as_str(),
        model_id,
        prompt_version,
        confidence,
        now_unix_ms as i64
    ])?;
    conn.prepare_cached(&format!(
        "INSERT INTO classification_current (message_id, kind, category, source, updated_at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(message_id, kind) DO UPDATE SET
           category = excluded.category,
           source = excluded.source,
           updated_at_unix_ms = excluded.updated_at_unix_ms{pointer_guard}"
    ))?
    .execute(params![
        message_id,
        kind.as_str(),
        category,
        source.as_str(),
        now_unix_ms as i64
    ])?;
    if matches!(kind, ClassificationKind::Type)
        && !effective_classification(conn, message_id, ClassificationKind::Type)?
            .is_some_and(|current| current.category == "personal")
    {
        conn.prepare_cached(
            "DELETE FROM classification_current
              WHERE message_id = ?1 AND kind = 'gesture' AND source = 'model'",
        )?
        .execute(params![message_id])?;
    }
    Ok(())
}

pub(crate) fn effective_classification(
    conn: &Connection,
    message_id: i64,
    kind: ClassificationKind,
) -> rusqlite::Result<Option<EffectiveClassification>> {
    conn.query_row(
        "SELECT kind, category, source, updated_at_unix_ms
         FROM classification_current WHERE message_id = ?1 AND kind = ?2",
        params![message_id, kind.as_str()],
        |row| {
            Ok(EffectiveClassification {
                kind: row.get(0)?,
                category: row.get(1)?,
                source: row.get(2)?,
                updated_at_unix_ms: row.get(3)?,
            })
        },
    )
    .optional()
}

/// Full history for one message and kind, oldest first.
pub(crate) fn history(
    conn: &Connection,
    message_id: i64,
    kind: ClassificationKind,
) -> rusqlite::Result<Vec<ClassificationRecord>> {
    let mut stmt = conn.prepare(
        "SELECT kind, category, source, model_id, prompt_version, confidence, created_at_unix_ms
         FROM classifications WHERE message_id = ?1 AND kind = ?2
         ORDER BY created_at_unix_ms, id",
    )?;
    let rows = stmt.query_map(params![message_id, kind.as_str()], |row| {
        Ok(ClassificationRecord {
            kind: row.get(0)?,
            category: row.get(1)?,
            source: row.get(2)?,
            model_id: row.get(3)?,
            prompt_version: row.get(4)?,
            confidence: row.get(5)?,
            created_at_unix_ms: row.get(6)?,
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
    const RULES: ClassificationSource = ClassificationSource::Rules;
    const USER: ClassificationSource = ClassificationSource::User;
    const TYPE: ClassificationKind = ClassificationKind::Type;
    const GESTURE: ClassificationKind = ClassificationKind::Gesture;

    #[test]
    fn source_maps_to_db_strings() {
        assert_eq!(MODEL.as_str(), "model");
        assert_eq!(RULES.as_str(), "rules");
        assert_eq!(USER.as_str(), "user");
    }

    #[test]
    fn kind_maps_to_db_strings() {
        assert_eq!(TYPE.as_str(), "type");
        assert_eq!(GESTURE.as_str(), "gesture");
    }

    #[test]
    fn effective_flips_from_model_to_user() {
        let dir = scratch("flip");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            1_000,
        )
        .unwrap();
        let first = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(first.kind, "type");
        assert_eq!(first.category, "receipt");
        assert_eq!(first.source, "model");
        assert_eq!(first.updated_at_unix_ms, 1_000);

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 2_000).unwrap();
        let second = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(second.category, "personal");
        assert_eq!(second.source, "user");
        assert_eq!(second.updated_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_after_user_leaves_pointer_alone_but_appends_history() {
        let dir = scratch("guard-model-after-user");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 1_000).unwrap();
        set_classification(
            &conn,
            1001,
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "personal");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 1_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "receipt");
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
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            None,
            None,
            1_000,
        )
        .unwrap();
        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 2_000).unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "personal");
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
            TYPE,
            "receipt",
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
            TYPE,
            "newsletter",
            MODEL,
            Some("gemma"),
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "newsletter");
        assert_eq!(effective.source, "model");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_after_user_moves_the_pointer() {
        let dir = scratch("guard-user-after-user");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 1_000).unwrap();
        set_classification(&conn, 1001, TYPE, "receipt", USER, None, None, None, 2_000).unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "receipt");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rules_displaces_model() {
        let dir = scratch("guard-rules-after-model");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            TYPE,
            "receipt",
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
            TYPE,
            "newsletter",
            RULES,
            None,
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "newsletter");
        assert_eq!(effective.source, "rules");
        assert_eq!(effective.updated_at_unix_ms, 2_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "newsletter");
        assert_eq!(rows[1].source, "rules");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_never_displaces_rules() {
        let dir = scratch("guard-model-after-rules");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            TYPE,
            "newsletter",
            RULES,
            None,
            None,
            None,
            1_000,
        )
        .unwrap();
        set_classification(
            &conn,
            1001,
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "newsletter");
        assert_eq!(effective.source, "rules");
        assert_eq!(effective.updated_at_unix_ms, 1_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "receipt");
        assert_eq!(rows[1].source, "model");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rules_never_displaces_user() {
        let dir = scratch("guard-rules-after-user");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 1_000).unwrap();
        set_classification(
            &conn,
            1001,
            TYPE,
            "newsletter",
            RULES,
            None,
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "personal");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 1_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "newsletter");
        assert_eq!(rows[1].source, "rules");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_displaces_rules() {
        let dir = scratch("guard-user-after-rules");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(
            &conn,
            1001,
            TYPE,
            "newsletter",
            RULES,
            None,
            None,
            None,
            1_000,
        )
        .unwrap();
        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 2_000).unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "personal");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 2_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "personal");
        assert_eq!(rows[1].source, "user");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The tx-scoped primitive the typefloor paths call
    /// mid-transaction: a rules write never displaces a user
    /// pointer but still lands in history, displaces a model
    /// pointer, and a later model write in the same transaction
    /// cannot take it back.
    #[test]
    fn tx_scoped_primitive_keeps_source_precedence() {
        let dir = scratch("tx-primitive-precedence");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 1_000).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        set_classification_tx(&tx, 1001, TYPE, "receipt", RULES, None, None, None, 2_000).unwrap();
        tx.commit().unwrap();

        let effective = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "personal");
        assert_eq!(effective.source, "user");
        assert_eq!(effective.updated_at_unix_ms, 1_000);
        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].category, "receipt");
        assert_eq!(rows[1].source, "rules");

        set_classification(
            &conn,
            1002,
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            None,
            None,
            1_000,
        )
        .unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        set_classification_tx(
            &tx,
            1002,
            TYPE,
            "newsletter",
            RULES,
            None,
            None,
            None,
            2_000,
        )
        .unwrap();
        set_classification_tx(
            &tx,
            1002,
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            None,
            None,
            3_000,
        )
        .unwrap();
        tx.commit().unwrap();

        let effective = effective_classification(&conn, 1002, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "newsletter");
        assert_eq!(effective.source, "rules");
        assert_eq!(effective.updated_at_unix_ms, 2_000);
        let rows = history(&conn, 1002, TYPE).unwrap();
        assert_eq!(rows.len(), 3);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn type_and_gesture_are_independent_pointers() {
        let dir = scratch("independent-kinds");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 1_000).unwrap();
        set_classification(
            &conn,
            1001,
            GESTURE,
            "thank-you",
            RULES,
            None,
            None,
            None,
            2_000,
        )
        .unwrap();

        let effective_type = effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective_type.kind, "type");
        assert_eq!(effective_type.category, "personal");
        assert_eq!(effective_type.source, "user");
        let effective_gesture = effective_classification(&conn, 1001, GESTURE)
            .unwrap()
            .unwrap();
        assert_eq!(effective_gesture.kind, "gesture");
        assert_eq!(effective_gesture.category, "thank-you");
        assert_eq!(effective_gesture.source, "rules");
        assert_eq!(history(&conn, 1001, TYPE).unwrap().len(), 1);
        assert_eq!(history(&conn, 1001, GESTURE).unwrap().len(), 1);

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
            TYPE,
            "receipt",
            MODEL,
            Some("gemma"),
            Some("v1"),
            Some(0.8),
            1_000,
        )
        .unwrap();
        set_classification(&conn, 1001, TYPE, "personal", USER, None, None, None, 2_000).unwrap();

        let rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "type");
        assert_eq!(rows[0].category, "receipt");
        assert_eq!(rows[0].source, "model");
        assert_eq!(rows[0].model_id.as_deref(), Some("gemma"));
        assert_eq!(rows[0].prompt_version.as_deref(), Some("v1"));
        assert_eq!(rows[0].confidence, Some(0.8));
        assert_eq!(rows[0].created_at_unix_ms, 1_000);
        assert_eq!(rows[1].category, "personal");
        assert_eq!(rows[1].source, "user");
        assert_eq!(rows[1].model_id, None);
        assert_eq!(rows[1].confidence, None);
        assert_eq!(rows[1].created_at_unix_ms, 2_000);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn history_is_filtered_by_kind() {
        let dir = scratch("history-by-kind");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        set_classification(&conn, 1001, TYPE, "receipt", MODEL, None, None, None, 1_000).unwrap();
        set_classification(
            &conn,
            1001,
            GESTURE,
            "thank-you",
            RULES,
            None,
            None,
            None,
            2_000,
        )
        .unwrap();

        let type_rows = history(&conn, 1001, TYPE).unwrap();
        assert_eq!(type_rows.len(), 1);
        assert_eq!(type_rows[0].kind, "type");
        assert_eq!(type_rows[0].category, "receipt");
        assert_eq!(type_rows[0].source, "model");
        let gesture_rows = history(&conn, 1001, GESTURE).unwrap();
        assert_eq!(gesture_rows.len(), 1);
        assert_eq!(gesture_rows[0].kind, "gesture");
        assert_eq!(gesture_rows[0].category, "thank-you");
        assert_eq!(gesture_rows[0].source, "rules");

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ledger_persists_across_reconnect() {
        let dir = scratch("persist");
        let db = dir.join("anymatter.db");
        let conn = schema::open(&db).unwrap();
        set_classification(&conn, 1001, TYPE, "receipt", USER, None, None, None, 5_000).unwrap();
        drop(conn);

        let reopened = schema::open(&db).unwrap();
        let effective = effective_classification(&reopened, 1001, TYPE)
            .unwrap()
            .unwrap();
        assert_eq!(effective.category, "receipt");
        assert_eq!(effective.source, "user");
        assert_eq!(history(&reopened, 1001, TYPE).unwrap().len(), 1);
        drop(reopened);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unknown_message_has_no_effective_classification() {
        let dir = scratch("unknown");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        assert!(effective_classification(&conn, 4242, TYPE)
            .unwrap()
            .is_none());
        assert!(history(&conn, 4242, TYPE).unwrap().is_empty());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_category_is_rejected_without_writing() {
        let dir = scratch("empty-category");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        assert!(set_classification(&conn, 1001, TYPE, "", MODEL, None, None, None, 1).is_err());
        assert!(effective_classification(&conn, 1001, TYPE)
            .unwrap()
            .is_none());
        assert!(history(&conn, 1001, TYPE).unwrap().is_empty());
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn closed_list_rejects_unknown_categories_for_every_source() {
        let dir = scratch("closed-vocabulary");
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();

        // Unknown type categories — including a gesture word, which is
        // not in the type vocabulary — reject for both sources.
        for source in [MODEL, USER] {
            assert!(
                set_classification(&conn, 1001, TYPE, "sports", source, None, None, None, 1)
                    .is_err()
            );
            assert!(set_classification(
                &conn,
                1001,
                TYPE,
                "thank-you",
                source,
                None,
                None,
                None,
                1
            )
            .is_err());
            // Unknown gesture categories — including a type word.
            assert!(set_classification(
                &conn,
                1001,
                GESTURE,
                "high-five",
                source,
                None,
                None,
                None,
                1
            )
            .is_err());
            assert!(set_classification(
                &conn, 1001, GESTURE, "receipt", source, None, None, None, 1
            )
            .is_err());
        }

        for kind in [TYPE, GESTURE] {
            assert!(effective_classification(&conn, 1001, kind)
                .unwrap()
                .is_none());
            assert!(history(&conn, 1001, kind).unwrap().is_empty());
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
