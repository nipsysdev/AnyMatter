//! Deterministic organization mint: no model runs here — an org
//! entity exists iff the person book says so.
//!
//! MINT LAW: a non-freemail registrable domain (eTLD+1, offline via
//! the compiled-in public suffix list) mints exactly one
//! organization when ≥2 distinct PERSON entities hold an address
//! alias on that domain; one holder is a confidence claim the seed
//! never makes. Shared mailboxes never count toward the bar.
//!
//! PIN LAW: authored `org_pin` events override the bar, the last pin
//! per domain winning by event order. A suppressed domain never
//! mints, however far above the bar it sits; a promoted domain mints
//! with a single person holder (the one-person consultancy), ordered
//! by that holder's first-seen date. A pin's optional `name` becomes
//! the org's display name. Freemail stays excluded under pins too —
//! the consumer-provider exclusion is a domain of the mint itself,
//! not a bar the user needs to raise.
//!
//! ALLOCATION LAW: org ids allocate ascending from
//! [`ORG_ID_BAND_BASE`] ordered by (the date the bar was first met,
//! domain BINARY). The bar date for a domain is the second-smallest
//! entity first-seen time — the moment the second person entity's
//! earliest alias on that domain landed (a promoted single-holder
//! domain uses its one first-seen). Identical observations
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

use rusqlite::{params, Connection, Transaction};
use serde_json::Value;

use super::matters::KbSource;
use super::ORG_ID_BAND_BASE;

/// Consumer mailbox providers that never mint an org. `gmx.*` covers
/// the provider's whole TLD family (gmx.de, gmx.com, gmx.net, …) by
/// prefix; the country variants keep French, German, Spanish, and
/// Italian consumer accounts from minting an "Outlook" or "Hotmail"
/// org. `laposte.net` is the French postal consumer provider.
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
    "hotmail.fr",
    "outlook.fr",
    "live.fr",
    "yahoo.fr",
    "outlook.de",
    "hotmail.de",
    "hotmail.co.uk",
    "outlook.es",
    "outlook.it",
    "t-online.de",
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
pub(crate) fn display_name_for_domain(registrable: &str) -> String {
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

/// The authored pin state for one domain: the last `org_pin` event
/// for the domain decides, so replay order is the pin order.
struct OrgPin {
    promote: bool,
    name: Option<String>,
}

fn org_pins(tx: &Transaction<'_>) -> rusqlite::Result<HashMap<String, OrgPin>> {
    let mut pins: HashMap<String, OrgPin> = HashMap::new();
    let mut stmt =
        tx.prepare("SELECT payload FROM entity_events WHERE kind = 'org_pin' ORDER BY id")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for payload in rows {
        let Some(value) = serde_json::from_str::<Value>(&payload?).ok() else {
            continue;
        };
        let (Some(domain), Some(action)) = (
            value.get("domain").and_then(Value::as_str),
            value.get("action").and_then(Value::as_str),
        ) else {
            continue;
        };
        pins.insert(
            domain.to_string(),
            OrgPin {
                promote: action == "promote",
                name: value
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
        );
    }
    Ok(pins)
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

fn mints_meeting_the_bar(
    by_domain: HashMap<String, HashMap<i64, i64>>,
    pins: &HashMap<String, OrgPin>,
) -> Vec<Mint> {
    let mut mints = Vec::new();
    for (domain, entities) in by_domain {
        let mut firsts = entities.into_values().collect::<Vec<_>>();
        firsts.sort_unstable();
        match pins.get(&domain) {
            // Suppressed: never mint, however far above the bar.
            Some(pin) if !pin.promote => continue,
            // Promoted: the single holder's first-seen is the bar.
            Some(_) => mints.push(Mint {
                domain,
                bar_at_unix_ms: firsts[0],
            }),
            None => {
                if firsts.len() < 2 {
                    continue;
                }
                mints.push(Mint {
                    domain,
                    bar_at_unix_ms: firsts[1],
                });
            }
        }
    }
    mints.sort_by(|a, b| {
        a.bar_at_unix_ms
            .cmp(&b.bar_at_unix_ms)
            .then_with(|| a.domain.cmp(&b.domain))
    });
    mints
}

/// Mint every org the person book qualifies, wiping nothing (the kb
/// wipe already emptied the tables); the authored pins steer the bar
/// and pin display names. Row stamps derive from the bar date — the
/// mint is clock-free. Returns the org count.
pub(super) fn rebuild_orgs(tx: &Transaction<'_>) -> rusqlite::Result<u64> {
    let pins = org_pins(tx)?;
    let mints = mints_meeting_the_bar(domain_entity_first_seen(tx)?, &pins);
    {
        let mut insert_entity = tx.prepare(
            "INSERT INTO entities (entity_id, type, created_at_unix_ms, updated_at_unix_ms)
             VALUES (?1, 'organization', ?2, ?2)",
        )?;
        let mut insert_org = tx.prepare(
            "INSERT INTO organizations (entity_id, display_name, domain)
             VALUES (?1, ?2, ?3)",
        )?;
        for (index, mint) in mints.iter().enumerate() {
            let entity_id = ORG_ID_BAND_BASE + index as i64;
            let display = pins
                .get(&mint.domain)
                .and_then(|pin| pin.name.clone())
                .unwrap_or_else(|| display_name_for_domain(&mint.domain));
            insert_entity.execute(params![entity_id, mint.bar_at_unix_ms])?;
            insert_org.execute(params![entity_id, display, mint.domain])?;
        }
    }
    Ok(mints.len() as u64)
}

/// Pin a domain's mint behavior through an `org_pin` ledger event —
/// `suppress` keeps the domain from ever minting, `promote` mints it
/// below the two-person bar, and an optional name pins the display
/// name. The domain canonicalizes to its registrable form, the same
/// reduction the mint applies to addresses; the org projection
/// reflects the pin on the next rebuild.
#[allow(dead_code)]
pub(crate) fn pin_org(
    conn: &Connection,
    domain: &str,
    action: &str,
    name: Option<&str>,
    now_ms: u64,
    source: KbSource,
) -> rusqlite::Result<()> {
    if !matches!(action, "suppress" | "promote") {
        return Err(rusqlite::Error::InvalidParameterName(
            "org pin action must be suppress or promote".to_string(),
        ));
    }
    let registrable = registrable_domain(domain).ok_or_else(|| {
        rusqlite::Error::InvalidParameterName("org pin domain is not registrable".to_string())
    })?;
    let payload = match name {
        Some(name) => serde_json::json!({ "domain": registrable, "action": action, "name": name }),
        None => serde_json::json!({ "domain": registrable, "action": action }),
    };
    conn.execute(
        "INSERT INTO entity_events (at_unix_ms, kind, payload, source)
         VALUES (?1, 'org_pin', ?2, ?3)",
        params![now_ms as i64, payload.to_string(), source.as_str()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use crate::store::kb::matters::create_matter;
    use crate::store::kb::matters::KbSource;
    use crate::store::kb::orgs::pin_org;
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

    /// The country variants of the consumer providers: two persons on
    /// outlook.fr mint nothing, and neither do the German, UK,
    /// Spanish, and Italian variants or gmx.net under the prefix
    /// rule.
    #[test]
    fn freemail_country_variants_never_mint() {
        let k = kbh("orgs-freemail-country");
        k.store
            .with_conn(|conn| {
                let senders = [
                    (10, "a@outlook.fr"),
                    (11, "b@outlook.fr"),
                    (12, "c@hotmail.fr"),
                    (13, "d@hotmail.fr"),
                    (14, "e@live.fr"),
                    (15, "f@live.fr"),
                    (16, "g@yahoo.fr"),
                    (17, "h@yahoo.fr"),
                    (18, "i@outlook.de"),
                    (19, "j@outlook.de"),
                    (20, "k@hotmail.de"),
                    (21, "l@hotmail.de"),
                    (22, "m@hotmail.co.uk"),
                    (23, "n@hotmail.co.uk"),
                    (24, "o@outlook.es"),
                    (25, "p@outlook.es"),
                    (26, "q@outlook.it"),
                    (27, "r@outlook.it"),
                    (28, "s@t-online.de"),
                    (29, "t@t-online.de"),
                    (30, "u@gmx.net"),
                    (31, "v@gmx.net"),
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
                assert_eq!(
                    count(conn, "organizations"),
                    0,
                    "no consumer-provider country variant closes the bar"
                );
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

    /// Authored pins steer the mint: suppress keeps a bar-meeting
    /// domain from minting (a subdomain pin suppresses the whole
    /// registrable domain), promote mints below the bar, and the
    /// last pin per domain wins.
    #[test]
    fn org_pins_suppress_and_promote_the_mint() {
        let k = kbh("orgs-pins");
        k.store
            .with_conn(|conn| {
                for (rowid, sender) in [
                    (10, "alice@halcyon.com"),
                    (11, "bob@halcyon.com"),
                    (12, "solo@atelier.fr"),
                ] {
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
                assert_eq!(count(conn, "organizations"), 1, "halcyon meets the bar");
                pin_org(conn, "halcyon.com", "suppress", None, 4_000, KbSource::User).unwrap();
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    count(conn, "organizations"),
                    0,
                    "a suppressed domain never mints, even above the bar"
                );
                pin_org(conn, "halcyon.com", "promote", None, 4_100, KbSource::User).unwrap();
                pin_org(conn, "atelier.fr", "promote", None, 4_150, KbSource::Model).unwrap();
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let orgs: Vec<String> = {
                    let mut stmt = conn
                        .prepare("SELECT domain FROM organizations ORDER BY entity_id")
                        .unwrap();
                    let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(
                    orgs,
                    vec!["atelier.fr".to_string(), "halcyon.com".to_string()],
                    "promote revives the suppressed domain and mints the one-person consultancy; \
                     atelier's earlier bar date sorts it first"
                );
                // The last pin wins: suppress after promote un-mints.
                pin_org(
                    conn,
                    "news.halcyon.com",
                    "suppress",
                    None,
                    4_200,
                    KbSource::User,
                )
                .unwrap();
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                let domains: Vec<String> = {
                    let mut stmt = conn
                        .prepare("SELECT domain FROM organizations ORDER BY entity_id")
                        .unwrap();
                    let mapped = stmt.query_map([], |r| r.get(0)).unwrap();
                    mapped.collect::<Result<Vec<_>, _>>().unwrap()
                };
                assert_eq!(
                    domains,
                    vec!["atelier.fr".to_string()],
                    "the later subdomain suppress pin wins over the earlier promote"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }

    /// A promote pin may carry a display-name pin that holds across
    /// rebuilds, and the writer rejects bad actions and junk domains
    /// with fixed strings.
    #[test]
    fn org_pin_name_stays_pinned_across_rebuilds() {
        let k = kbh("orgs-pin-name");
        k.store
            .with_conn(|conn| {
                msg(
                    conn,
                    Msg {
                        rowid: 10,
                        message_id: 1001,
                        sender: Some("solo@atelier.fr"),
                        date: 100,
                        ..Default::default()
                    },
                );
                pin_org(
                    conn,
                    "atelier.fr",
                    "promote",
                    Some("Atelier Architecture"),
                    4_000,
                    KbSource::User,
                )
                .unwrap();
            })
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    org_row(conn, "atelier.fr"),
                    (ORG_ID_BAND_BASE, "Atelier Architecture".to_string()),
                    "the pinned name beats the derived one"
                );
                Ok::<_, rusqlite::Error>(dump(conn, "organizations", "entity_id"))
            })
            .unwrap()
            .unwrap();
        rebuild(&k);
        k.store
            .with_conn(|conn| {
                assert_eq!(
                    org_row(conn, "atelier.fr"),
                    (ORG_ID_BAND_BASE, "Atelier Architecture".to_string()),
                    "the pin holds across rebuilds"
                );
                let fixed = |result: rusqlite::Result<()>| match result {
                    Err(rusqlite::Error::InvalidParameterName(msg)) => msg,
                    other => panic!("unexpected outcome: {other:?}"),
                };
                assert_eq!(
                    fixed(pin_org(
                        conn,
                        "atelier.fr",
                        "demote",
                        None,
                        4_100,
                        KbSource::User
                    )),
                    "org pin action must be suppress or promote"
                );
                assert_eq!(
                    fixed(pin_org(
                        conn,
                        "nolabel",
                        "promote",
                        None,
                        4_100,
                        KbSource::User
                    )),
                    "org pin domain is not registrable"
                );
                Ok::<_, rusqlite::Error>(())
            })
            .unwrap()
            .unwrap();
        drop(k.store);
        std::fs::remove_dir_all(k.dir).unwrap();
    }
}
