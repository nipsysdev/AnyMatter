//! Deterministic organization mint: no model runs here — an org
//! entity exists iff the person book says so.
//!
//! MINT LAW: a non-freemail registrable domain (eTLD+1, offline via
//! the compiled-in public suffix list) mints exactly one
//! organization when ≥2 distinct PERSON entities hold an address
//! alias on that domain; one holder is a confidence claim the seed
//! never makes. Shared mailboxes never count toward the bar.
//!
//! ALLOCATION LAW: org ids allocate ascending from
//! [`ORG_ID_BAND_BASE`] ordered by (the date the bar was first met,
//! domain BINARY). The bar date for a domain is the second-smallest
//! entity first-seen time — the moment the second person entity's
//! earliest alias on that domain landed. Identical observations
//! reproduce identical rows at identical ids; when a ledger merge
//! drops a domain below the bar, the next rebuild un-mints its org
//! and the survivors re-allocate by the same law.
//!
//! FREEMAIL: consumer mailbox providers are excluded — a domain
//! whose addresses are people's personal mailboxes is never an
//! organization. The set is a const here; widening it is the
//! authored-correction layer's to do.
//!
//! PRIVACY: display names are derived from domains only; log lines
//! carry counts only.

use std::collections::HashMap;

use rusqlite::{params, Transaction};

use super::ORG_ID_BAND_BASE;

/// Consumer mailbox providers that never mint an org. `gmx.*` covers
/// the provider's TLD family (gmx.de, gmx.com, …) by prefix.
const FREEMAIL_DOMAINS: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "msn.com",
    "icloud.com",
    "me.com",
    "mac.com",
    "yahoo.com",
    "proton.me",
    "protonmail.com",
    "aol.com",
    "web.de",
    "orange.fr",
    "free.fr",
    "wanadoo.fr",
    "laposte.net",
    "sfr.fr",
];
const FREEMAIL_DOMAIN_PREFIXES: &[&str] = &["gmx."];

/// The registrable domain (eTLD+1) of an email address, lowercased;
/// None for hosts the public suffix list cannot reduce to one
/// registrable domain (bare TLDs, single labels, junk).
pub(crate) fn registrable_domain(address: &str) -> Option<String> {
    let host = address.rsplit('@').next()?.to_ascii_lowercase();
    let domain = psl::domain(host.as_bytes())?;
    let registrable = std::str::from_utf8(domain.as_bytes()).ok()?;
    Some(registrable.to_string())
}

fn is_freemail(registrable: &str) -> bool {
    FREEMAIL_DOMAINS.contains(&registrable)
        || FREEMAIL_DOMAIN_PREFIXES
            .iter()
            .any(|prefix| registrable.starts_with(prefix))
}

/// `halcyon.com` → "Halcyon"; the registrable domain's first label
/// is by construction the first non-public label (`foo.co.uk` →
/// "Foo").
fn display_name_for_domain(registrable: &str) -> String {
    let label = registrable.split('.').next().unwrap_or(registrable);
    let lowered = label.to_ascii_lowercase();
    let mut chars = lowered.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => lowered,
    }
}

/// One mint candidate after the bar closed.
struct Mint {
    domain: String,
    bar_at_unix_ms: i64,
}

/// The per-domain, per-entity earliest alias landing time: the input
/// to the bar computation.
fn domain_entity_first_seen(
    tx: &Transaction<'_>,
) -> rusqlite::Result<HashMap<String, HashMap<i64, i64>>> {
    let mut stmt = tx.prepare(
        "SELECT lower(a.value), a.entity_id, a.created_at_unix_ms
           FROM entity_aliases a
           JOIN entities e ON e.entity_id = a.entity_id
          WHERE a.kind = 'address' AND e.type = 'person'",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut by_domain: HashMap<String, HashMap<i64, i64>> = HashMap::new();
    for row in rows {
        let (address, entity_id, created_at) = row?;
        let Some(registrable) = registrable_domain(&address) else {
            continue;
        };
        if is_freemail(&registrable) {
            continue;
        }
        let entities = by_domain.entry(registrable).or_default();
        let first = entities.entry(entity_id).or_insert(created_at);
        if created_at < *first {
            *first = created_at;
        }
    }
    Ok(by_domain)
}

fn mints_meeting_the_bar(by_domain: HashMap<String, HashMap<i64, i64>>) -> Vec<Mint> {
    let mut mints = Vec::new();
    for (domain, entities) in by_domain {
        if entities.len() < 2 {
            continue;
        }
        let mut firsts = entities.into_values().collect::<Vec<_>>();
        firsts.sort_unstable();
        mints.push(Mint {
            domain,
            bar_at_unix_ms: firsts[1],
        });
    }
    mints.sort_by(|a, b| {
        a.bar_at_unix_ms
            .cmp(&b.bar_at_unix_ms)
            .then_with(|| a.domain.cmp(&b.domain))
    });
    mints
}

/// Mint every org the person book qualifies, wiping nothing (the kb
/// wipe already emptied the tables). Returns the org count.
pub(super) fn rebuild_orgs(tx: &Transaction<'_>, now_ms: u64) -> rusqlite::Result<u64> {
    let mints = mints_meeting_the_bar(domain_entity_first_seen(tx)?);
    {
        let mut insert_entity = tx.prepare(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
             VALUES (?1, 'organization', ?2, ?3)",
        )?;
        let mut insert_org = tx.prepare(
            "INSERT INTO organizations (entity_id, display_name, domain)
             VALUES (?1, ?2, ?3)",
        )?;
        for (index, mint) in mints.iter().enumerate() {
            let entity_id = ORG_ID_BAND_BASE + index as i64;
            insert_entity.execute(params![entity_id, mint.bar_at_unix_ms, now_ms as i64])?;
            insert_org.execute(params![
                entity_id,
                display_name_for_domain(&mint.domain),
                mint.domain
            ])?;
        }
    }
    Ok(mints.len() as u64)
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use crate::store::kb::matters::create_matter;
    use crate::store::kb::matters::KbSource;
    use crate::store::kb::testkit::{count, dump, entity_type, event, kbh, msg, rebuild, Msg};
    use crate::store::kb::ORG_ID_BAND_BASE;

    fn org_row(conn: &rusqlite::Connection, domain: &str) -> (i64, String) {
        conn.query_row(
            "SELECT entity_id, display_name FROM organizations WHERE domain = ?1",
            params![domain],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    }

    /// Two person entities on one registrable domain mint exactly one
    /// org at the band base; a single holder never does, and shared
    /// mailboxes on the domain do not count toward the bar.
    #[test]
    fn two_persons_on_a_domain_mint_one_org() {
        let k = kbh("orgs-bar");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("alice@halcyon.com"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("bob@halcyon.com"),
                        date: 200,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 12,
                        message_id: 1003,
                        sender: Some("solo@atelier.fr"),
                        date: 300,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 13,
                        message_id: 1004,
                        sender: Some("noreply@news.halcyon.com"),
                        date: 400,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        let counts = rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(counts.orgs, 1);
                let (entity, display) = org_row(conn, "halcyon.com");
                assert_eq!(entity, ORG_ID_BAND_BASE);
                assert_eq!(display, "Halcyon");
                assert_eq!(entity_type(conn, entity), "organization");
                assert_eq!(
                    count(conn, "organizations"),
                    1,
                    "one holder and a shared mailbox never close the bar"
                );
                let created: i64 = conn
                    .query_row(
                        "SELECT created_at_unix_ms FROM entities WHERE entity_id = ?1",
                        params![entity],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(created, 200_000, "the bar date is the second first-seen");
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The freemail exclusion set and its gmx prefix rule: consumer
    /// providers never mint, however many persons hold addresses
    /// there.
    #[test]
    fn freemail_domains_never_mint() {
        let k = kbh("orgs-freemail");
        k.store
            .with_conn(|conn| {
                let senders = [
                    (10, "a@gmail.com"),
                    (11, "b@gmail.com"),
                    (12, "c@gmx.de"),
                    (13, "d@gmx.com"),
                    (14, "e@orange.fr"),
                    (15, "f@orange.fr"),
                ];
                for (rowid, sender) in senders {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some(sender),
                            date: 100,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        let counts = rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(counts.orgs, 0);
                assert_eq!(count(conn, "organizations"), 0);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Allocation orders by the bar date first, then domain BINARY;
    /// second-level public suffixes resolve to their registrable
    /// domain with the first non-public label as the display name.
    /// Two rebuilds reproduce the rows byte-identically.
    #[test]
    fn allocation_orders_by_bar_date_then_domain_binary() {
        let k = kbh("orgs-allocation");
        k.store
            .with_conn(|conn| {
                // beta.test's bar closes at 200; alpha.test's at 400 —
                // date wins over the binary order that would pick
                // alpha first. foo.co.uk closes at 200 too, and its
                // BINARY order places it after alpha.test.
                for (rowid, sender, date) in [
                    (10, "a@beta.test", 100),
                    (11, "b@beta.test", 200),
                    (12, "c@alpha.test", 300),
                    (13, "d@alpha.test", 400),
                    (14, "e@foo.co.uk", 150),
                    (15, "f@foo.co.uk", 200),
                ] {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some(sender),
                            date,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        rebuild(&k);
        let first = k
            .store
            .with_conn(|conn| {
                let rows: Vec<(i64, String, String)> = {
                    let mut stmt = conn
                        .prepare(
                            "SELECT entity_id, domain, display_name FROM organizations
                              ORDER BY entity_id",
                        )
                        .unwrap();
                    let mapped = stmt
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                        .unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(
                    rows,
                    vec![
                        (ORG_ID_BAND_BASE, "beta.test".to_string(), "Beta".to_string()),
                        (
                            ORG_ID_BAND_BASE + 1,
                            "foo.co.uk".to_string(),
                            "Foo".to_string()
                        ),
                        (
                            ORG_ID_BAND_BASE + 2,
                            "alpha.test".to_string(),
                            "Alpha".to_string()
                        ),
                    ],
                    "bar date first (alpha last despite binary order), then domain BINARY within the same date"
                );
                Ok::<_, rusqlite::Error>(dump(conn, "organizations", "entity_id"))
            })
            .unwrap()
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(dump(conn, "organizations", "entity_id"), first);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// Orgs mint after ledger replay: a merge that folds a domain's
    /// two holders into one person un-mints the org on the next
    /// rebuild.
    #[test]
    fn merge_below_the_bar_un_mints_on_rebuild() {
        let k = kbh("orgs-merge");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("one@halcyon.com"),
                        date: 100,
                        ..Default::default()
                    },
                );
                msg(
                    conn,
                    Msg {
                        rowid: 11,
                        message_id: 1002,
                        sender: Some("two@halcyon.com"),
                        date: 200,
                        ..Default::default()
                    },
                );
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(count(conn, "organizations"), 1);
                // Allocation order: one@ precedes two@ BINARY, so two
                // holds the loser id.
                event(conn, "merge", Some(1), Some(2), None, None, "{}");
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    count(conn, "organizations"),
                    0,
                    "one person left on the domain: the bar no longer holds"
                );
                let org_entities: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM entities WHERE type = 'organization'",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(org_entities, 0);
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The org band never pushes matter allocation: with orgs minted
    /// above the matter band, a fresh matter still takes the matter
    /// band base.
    #[test]
    fn org_band_never_pushes_matter_allocation() {
        let k = kbh("orgs-bands");
        k.store
            .with_conn(|conn| {
                for (rowid, sender) in [(10, "a@halcyon.com"), (11, "b@halcyon.com")] {
                    msg(
                        conn,
                        Msg {
                            rowid,
                            message_id: rowid * 10,
                            sender: Some(sender),
                            date: 100,
                            ..Default::default()
                        },
                    );
                }
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert!(org_row(conn, "halcyon.com").0 >= ORG_ID_BAND_BASE);
                let matter = create_matter(conn, "Banded", "", 4_000, KbSource::User).unwrap();
                assert!(
                    matter < ORG_ID_BAND_BASE,
                    "matters allocate below the org band"
                );
            })
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// The registrable-domain resolver: addresses reduce to their
    /// eTLD+1, subdomains fold onto it, and junk stays None.
    #[test]
    fn registrable_domain_folds_subdomains() {
        use super::registrable_domain;
        assert_eq!(
            registrable_domain("alice@halcyon.com").as_deref(),
            Some("halcyon.com")
        );
        assert_eq!(
            registrable_domain("Alice@MAIL.news.halcyon.com").as_deref(),
            Some("halcyon.com")
        );
        assert_eq!(
            registrable_domain("e@foo.co.uk").as_deref(),
            Some("foo.co.uk")
        );
        assert_eq!(registrable_domain("nolabel").as_deref(), None);
    }
}
