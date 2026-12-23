use super::registry::{active_source, insert_active, ActiveSource, SourceKind};
use crate::store::Store;

/// (origin, url) for every mailbox row, lowest mail_rowid first.
/// None when the read itself fails — a transient failure must not
/// read as "no data", or a legacy install would stay unregistered
/// while its real mbox data sits unread.
fn mailbox_origin_urls(store: &Store) -> Option<Vec<(String, String)>> {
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
}

/// The pure backfill decision for an install whose data predates the
/// registry. Import rows register one mbox source; apple-origin rows
/// are legacy residue — they never register a source anymore (the
/// Apple Mail source kind no longer exists), and an install with no
/// mailbox rows at all stays unregistered so the dialog blocks.
#[derive(Clone, PartialEq, Eq, Debug)]
struct BackfillDecision {
    source: ActiveSource,
    residue_kept: bool,
}

fn backfill_choice(rows: &[(String, String)]) -> Option<BackfillDecision> {
    let has_apple = rows.iter().any(|(origin, _)| origin == "apple");
    // No import-origin row — a fresh store or apple-only residue —
    // yields None: the caller leaves the install unregistered.
    let import = rows.iter().find(|(origin, _)| origin == "import")?;
    let label = import
        .1
        .strip_prefix("mbox-import://")
        .unwrap_or(&import.1)
        .to_string();
    Some(BackfillDecision {
        source: ActiveSource {
            kind: SourceKind::Mbox,
            label,
            // A backfilled source has no import-time headers to
            // re-derive from: the label stays the identity.
            address: None,
        },
        residue_kept: has_apple,
    })
}

/// Startup repair for installs whose data predates the source
/// registry: with no active source row but mailbox rows on disk,
/// register the mbox source the import data belongs to instead of
/// blocking the dialog behind a wipe. Idempotent — the active-source
/// check short-circuits and the partial unique index backstops the
/// insert.
pub(crate) fn backfill_source(store: &Store) {
    if active_source(store).is_some() {
        return;
    }
    let Some(rows) = mailbox_origin_urls(store) else {
        eprintln!("[anymatter:account] upgrade backfill skipped: mailbox read failed");
        return;
    };
    let Some(decision) = backfill_choice(&rows) else {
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
                    "[anymatter:account] upgrade backfill: legacy apple mailboxes kept as residue"
                );
            }
        }
        Err(code) => eprintln!("[anymatter:account] upgrade backfill failed: {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::test_support::{insert_mailbox, open_store};

    #[test]
    fn fresh_store_stays_unregistered() {
        let (store, dir) = open_store("backfill-fresh");
        backfill_source(&store);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A failed mailbox read must not read as "no data": the backfill
    /// skips instead of registering a source the rows contradict.
    #[test]
    fn a_mailbox_read_failure_skips_the_backfill() {
        let (store, _dir) =
            crate::account::test_support::open_store_guarded("backfill-read-failure");
        store
            .with_conn(|conn| conn.execute("DROP TABLE mailboxes", []))
            .unwrap()
            .unwrap();
        backfill_source(&store);
        assert_eq!(
            active_source(&store),
            None,
            "a failed read registers nothing"
        );
    }

    #[test]
    fn import_rows_register_mbox_with_the_url_stem() {
        let (store, dir) = open_store("backfill-import");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Legacy apple-origin rows are residue: they never register a
    /// source, and mixed data registers the mbox source the import
    /// rows own while the apple rows stay untouched.
    #[test]
    fn apple_rows_are_residue_and_import_rows_still_win() {
        let (store, dir) = open_store("backfill-mixed");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store);
        let active = active_source(&store).unwrap();
        assert_eq!(active.kind, SourceKind::Mbox);
        assert_eq!(active.label, "Fixture Export");
        assert_eq!(
            backfill_choice(&mailbox_origin_urls(&store).unwrap()).unwrap(),
            BackfillDecision {
                source: active,
                residue_kept: true,
            }
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Apple-only data registers nothing: the account dialog blocks
    /// and the user chooses an mbox import, instead of resurrecting a
    /// source kind the app no longer supports.
    #[test]
    fn apple_only_data_registers_nothing() {
        let (store, dir) = open_store("backfill-apple-only");
        insert_mailbox(&store, 1, "file:///Mail/Inbox.mbox", "apple");
        backfill_source(&store);
        assert_eq!(active_source(&store), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn backfill_is_idempotent_and_never_overrides_a_live_registry() {
        let (store, dir) = open_store("backfill-idempotent");
        insert_mailbox(&store, 1, "mbox-import://Fixture Export", "import");
        backfill_source(&store);
        backfill_source(&store);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        // A registry the user (or an earlier run) already chose wins.
        store.reset(2_000).unwrap();
        insert_mailbox(&store, 2, "file:///Mail/Inbox.mbox", "apple");
        insert_active(&store, SourceKind::Mbox, "Fixture Export").unwrap();
        backfill_source(&store);
        assert_eq!(active_source(&store).unwrap().label, "Fixture Export");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
