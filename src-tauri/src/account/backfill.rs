use std::path::Path;

use super::registry::{active_source, insert_active, ActiveSource, SourceKind};
use crate::store::Store;

/// (origin, url) for every mailbox row, lowest mail_rowid first.
fn mailbox_origin_urls(store: &Store) -> Vec<(String, String)> {
    store
        .with_conn(|conn| -> rusqlite::Result<Vec<(String, String)>> {
            let mut statement =
                conn.prepare("SELECT origin, url FROM mailboxes ORDER BY mail_rowid")?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .and_then(|rows| rows.ok())
        .unwrap_or_default()
}

/// The pure backfill decision: what an install whose registry is empty
/// but whose data predates it should be registered as. Data speaks
/// first — apple rows register Apple Mail (import rows beside them are
/// kept as residue); import-only rows register one mbox source labelled
/// with the stem of the first import url, and a stale consent flag
/// beside them is forgotten (the data says the source is the import).
/// Only an install with no mailbox rows at all falls back to the
/// consent flag; fresh state stays unregistered so the dialog blocks
/// as designed.
#[derive(Clone, PartialEq, Eq, Debug)]
struct BackfillDecision {
    source: ActiveSource,
    residue_kept: bool,
    forget_consent: bool,
}

fn backfill_choice(rows: &[(String, String)], consent: bool) -> Option<BackfillDecision> {
    let has_apple = rows.iter().any(|(origin, _)| origin == "apple");
    let has_import = rows.iter().any(|(origin, _)| origin == "import");
    if has_apple {
        return Some(BackfillDecision {
            source: ActiveSource {
                kind: SourceKind::Apple,
                label: "Apple Mail".to_string(),
            },
            residue_kept: has_import,
            forget_consent: false,
        });
    }
    if has_import {
        let label = rows
            .iter()
            .find(|(origin, _)| origin == "import")
            .map(|(_, url)| url.strip_prefix("mbox-import://").unwrap_or(url))
            .unwrap_or("mbox")
            .to_string();
        return Some(BackfillDecision {
            source: ActiveSource {
                kind: SourceKind::Mbox,
                label,
            },
            residue_kept: false,
            forget_consent: consent,
        });
    }
    if consent {
        return Some(BackfillDecision {
            source: ActiveSource {
                kind: SourceKind::Apple,
                label: "Apple Mail".to_string(),
            },
            residue_kept: false,
            forget_consent: false,
        });
    }
    None
}

/// Startup repair for installs whose data predates the source
/// registry: with no active source row but mailbox rows on disk,
/// register the source the data belongs to instead of blocking the
/// dialog behind a wipe. Idempotent — the active-source check short-
/// circuits and the partial unique index backstops the insert.
pub(crate) fn backfill_source(store: &Store, data_dir: &Path) {
    if active_source(store).is_some() {
        return;
    }
    let rows = mailbox_origin_urls(store);
    let consent = crate::ingest::consent_flag_path(data_dir).exists();
    let Some(decision) = backfill_choice(&rows, consent) else {
        return;
    };
    match insert_active(store, decision.source.kind, &decision.source.label) {
        Ok(_) => {
            eprintln!(
                "[anymatter:account] upgrade backfill: active {} source '{}' registered from existing data",
                decision.source.kind.as_str(),
                decision.source.label
            );
            if decision.residue_kept {
                eprintln!(
                    "[anymatter:account] upgrade backfill: pre-registry import mailboxes kept as residue"
                );
            }
            if decision.forget_consent {
                match std::fs::remove_file(crate::ingest::consent_flag_path(data_dir)) {
                    Ok(()) => eprintln!(
                        "[anymatter:account] upgrade backfill: stale consent flag forgotten — the data says mbox"
                    ),
                    Err(e) => eprintln!(
                        "[anymatter:account] upgrade backfill: consent flag removal failed ({e})"
                    ),
                }
            }
        }
        Err(code) => eprintln!("[anymatter:account] upgrade backfill failed: {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::test_support::{insert_mailbox, open_store, write_consent_flag};

    #[test]
    fn fresh_store_stays_unregistered() {
        let (store, dir) = open_store("backfill-fresh");
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn apple_rows_register_apple_mail() {
        let (store, dir) = open_store("backfill-apple");
        insert_mailbox(&store, 1, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn consent_flag_alone_registers_apple_mail() {
        let (store, dir) = open_store("backfill-consent");
        write_consent_flag(&dir);
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_rows_register_mbox_with_the_url_stem() {
        let (store, dir) = open_store("backfill-import");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn mixed_data_goes_apple_and_keeps_the_import_residue() {
        let (store, dir) = open_store("backfill-mixed");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Apple);
        assert_eq!(active.label, "Apple Mail");
        assert_eq!(
            backfill_choice(&mailbox_origin_urls(&store), false).unwrap(),
            BackfillDecision {
                source: active,
                residue_kept: true,
                forget_consent: false,
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn import_rows_with_a_stale_consent_flag_read_mbox_and_forget_the_flag() {
        let (store, dir) = open_store("backfill-import-over-consent");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        write_consent_flag(&dir);
        backfill_source(&store, &dir);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Fixture Export");
        assert!(
            !crate::ingest::consent_flag_path(&dir).exists(),
            "the stale consent flag is forgotten: the data says the source is the import"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backfill_is_idempotent_and_never_overrides_a_live_registry() {
        let (store, dir) = open_store("backfill-idempotent");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store, &dir);
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        // A registry the user (or an earlier run) already chose wins.
        store.reset(2_000).unwrap();
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        backfill_source(&store, &dir);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
