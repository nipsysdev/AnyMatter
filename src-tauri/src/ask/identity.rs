//! Identity layer of ask: the contact directory loaded from facts —
//! correspondent display names plus the user's own personas — and
//! name→address resolution for router sender/to values. Resolution
//! folds names with `normalize_for_span`: an exact display-name match
//! wins, then a bare first name; a collision resolves to every
//! matching address so the grounding card can say so. Values that
//! already are addresses, or names with no directory match, pass
//! through untouched and ride the FTS phrase path as before.

use rusqlite::Connection;

use crate::store::facts::layer1::normalize_for_span;
use crate::store::facts::{contact_display_names, own_identities};

/// Senders whose address self-declares that no human reads the
/// mailbox. The declaration is the sender's own, so it is a reliable
/// person-vs-machine signal without classification guesswork. Local
/// parts carry it as a prefix ("noreply@", "service@") or a
/// transactional word anywhere ("invoice+acct@", "receipts@"), in
/// English or French; list domains declare it too
/// ("team@newsletter.example"). Never match bare "info" — humans use
/// info@ addresses for real correspondence.
pub(crate) fn automated_sender(address: &str) -> bool {
    let Some((local_raw, domain)) = address.split_once('@') else {
        return false;
    };
    // Plus-addressing ("invoice+acct_1@") routes to a bucket, not a
    // person: the label before the + is the sender's self-description.
    let local = local_raw
        .split('+')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    let domain = domain.to_lowercase();
    const PREFIXES: &[&str] = &[
        "noreply",
        "no-reply",
        "no_reply",
        "donotreply",
        "notifications",
        "newsletter",
        "jobalerts",
        "service",
        "bounce",
        "postmaster",
        "jobs",
        "advertise",
        "automated",
        "team",
        "ne-pas-repondre",
        "ne_pas_repondre",
        "nepasrepondre",
    ];
    const CONTAINS: &[&str] = &["invoice", "receipt", "statement", "billing", "noreply"];
    PREFIXES.iter().any(|p| local.starts_with(p))
        || CONTAINS.iter().any(|w| local.contains(w))
        || domain.contains("newsletter")
}

pub(crate) struct Directory {
    /// One display name per correspondent address.
    contacts: Vec<(String, String)>,
    /// The user: several persona names per own address may coexist.
    own: Vec<(String, String)>,
}

#[allow(dead_code)] // wired into the ask flow with the executor layer
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Resolution {
    /// Already an address, or no directory match: keep the raw value.
    PassThrough,
    /// Exactly one address carries this name.
    Unique { address: String },
    /// Several addresses share the name — all of them are the contact.
    Ambiguous { addresses: Vec<String> },
}

#[allow(dead_code)] // wired into the ask flow with the executor layer
impl Resolution {
    /// Every address the value resolved to (empty on pass-through).
    pub(crate) fn addresses(&self) -> &[String] {
        match self {
            Self::PassThrough => &[],
            Self::Unique { address } => std::slice::from_ref(address),
            Self::Ambiguous { addresses } => addresses,
        }
    }
}

#[allow(dead_code)] // wired into the ask flow with the executor layer
/// Articles and email nouns carry no identity semantics, but the
/// router sometimes emits them anyway ("the urasie address"). They
/// are stripped from the EDGES of a scope value only — never between
/// name tokens.
const SCOPE_FILLER: &[&str] = &[
    "the", "a", "an", "this", "that", "my", "email", "mail", "address", "account", "contact",
    "person", "name",
    // Reference words name no correspondent — the router sometimes
    // files them as a sender ("email from me to Roch").
    "me", "myself", "mine", "us", "our", "ours", "you", "your", "yours", "yourself", "i", "we",
    // Connectives surface at the edges of router phrases.
    "and", "or", "to", "from",
];

fn strip_scope_filler(value: &str) -> String {
    let mut tokens: Vec<&str> = value.split_whitespace().collect();
    while tokens
        .first()
        .is_some_and(|t| SCOPE_FILLER.contains(&t.to_lowercase().as_str()))
    {
        tokens.remove(0);
    }
    while tokens
        .last()
        .is_some_and(|t| SCOPE_FILLER.contains(&t.to_lowercase().as_str()))
    {
        tokens.pop();
    }
    tokens.join(" ")
}

/// "urasie.address": the router sometimes turns a phrase into a
/// pseudo-address — but a dot-token that IS a filler word ("address",
/// "email") is not a domain label, so it strips like the word it is.
fn strip_dotted_filler(value: &str) -> String {
    let filler = |token: &str| SCOPE_FILLER.contains(&token.to_lowercase().as_str());
    let mut tokens: Vec<&str> = value.split('.').collect();
    while tokens.first().is_some_and(|t| filler(t)) {
        tokens.remove(0);
    }
    while tokens.last().is_some_and(|t| filler(t)) {
        tokens.pop();
    }
    tokens.join(".")
}

impl Directory {
    pub(crate) fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let own = own_identities(conn)?;
        // The user is never their own correspondent: contact facts on
        // own addresses ("Xavier" resolving to the user) would make
        // the user a third party in cards, resolution, and greetings.
        let own_addresses: std::collections::HashSet<String> = own
            .iter()
            .map(|(address, _)| address.to_lowercase())
            .collect();
        let contacts = contact_display_names(conn)?
            .into_iter()
            .filter(|(address, _)| !own_addresses.contains(&address.to_lowercase()))
            .collect();
        Ok(Self { contacts, own })
    }

    pub(crate) fn from_rows(contacts: Vec<(String, String)>, own: Vec<(String, String)>) -> Self {
        Self { contacts, own }
    }

    #[allow(dead_code)] // wired into the ask flow with the prompt layer
    pub(crate) fn own(&self) -> &[(String, String)] {
        &self.own
    }

    /// A contact display name that belongs to the USER (an own
    /// persona, exactly or as its first name) — greeting examples must
    /// not offer "a conversation with yourself".
    pub(crate) fn is_own_name(&self, name: &str) -> bool {
        let folded = normalize_for_span(name);
        self.own.iter().any(|(_, persona)| {
            let person = normalize_for_span(persona);
            person == folded
                || (folded.split(' ').count() == 1
                    && person.split(' ').next() == Some(folded.as_str()))
        })
    }

    /// Best display name for an address, case-insensitive.
    #[allow(dead_code)] // wired into the ask flow with the card layer
    pub(crate) fn display_name(&self, address: &str) -> Option<&str> {
        self.contacts
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(address))
            .map(|(_, name)| name.as_str())
    }
    pub(crate) fn resolve(&self, value: &str) -> Resolution {
        let raw = value.trim();
        if raw.is_empty() || raw.contains('@') {
            return Resolution::PassThrough;
        }
        // Questions arrive possessive ("Roch's latest message"); the
        // directory holds bare names.
        let folded = normalize_for_span(raw);
        let needle = folded
            .strip_suffix("'s")
            .or_else(|| folded.strip_suffix("s'"))
            .unwrap_or(&folded)
            .to_string();
        if needle.is_empty() {
            return Resolution::PassThrough;
        }
        let addresses: Vec<String> = self
            .contacts
            .iter()
            .filter(|(_, name)| {
                let folded = normalize_for_span(name);
                if folded == needle {
                    return true;
                }
                // A bare first name matches on its first token alone;
                // multi-token input must match the whole name.
                needle.split(' ').count() == 1 && folded.split(' ').next() == Some(needle.as_str())
            })
            .map(|(address, _)| address.clone())
            .collect();
        match addresses.as_slice() {
            [] => Resolution::PassThrough,
            [one] => Resolution::Unique {
                address: one.clone(),
            },
            many => Resolution::Ambiguous {
                addresses: many.to_vec(),
            },
        }
    }

    /// Filter values for one side of the address equation: every
    /// resolved address, or the cleaned raw router value when
    /// resolution found nothing (an address, or a name the FTS phrase
    /// path handles as before). Empty means the question named no one.
    pub(crate) fn scope_for(&self, value: Option<&str>) -> Vec<String> {
        let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
            return Vec::new();
        };
        let cleaned = strip_scope_filler(raw);
        let cleaned = if !cleaned.contains('@') {
            let dedotted = strip_dotted_filler(&cleaned);
            if dedotted.is_empty() {
                cleaned
            } else {
                dedotted
            }
        } else {
            cleaned
        };
        if cleaned.is_empty() {
            return Vec::new();
        }
        match self.resolve(&cleaned) {
            Resolution::PassThrough => {
                // The router sometimes mangles an address with an
                // internal space ("ura sie.com"); the squashed twin
                // phrases and LIKEs correctly, so both ride along.
                if !cleaned.contains('@') && cleaned.contains('.') && cleaned.contains(' ') {
                    let squashed = cleaned.replace(' ', "");
                    return vec![cleaned, squashed];
                }
                vec![cleaned]
            }
            resolved => resolved.addresses().to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> Directory {
        Directory::from_rows(
            vec![
                ("b@example.test".to_string(), "Roch Dupont".to_string()),
                ("r2@example.test".to_string(), "Roch Ferrand".to_string()),
                ("a@example.test".to_string(), "Sarah Smith".to_string()),
                ("m@example.test".to_string(), "Mécrin Lys".to_string()),
            ],
            vec![("me@x.test".to_string(), "Xav".to_string())],
        )
    }

    #[test]
    fn exact_name_resolves_to_its_address() {
        assert_eq!(
            directory().resolve("Sarah Smith"),
            Resolution::Unique {
                address: "a@example.test".to_string()
            }
        );
    }

    #[test]
    fn bare_first_name_resolves_unique_or_ambiguous() {
        assert_eq!(
            directory().resolve("Sarah"),
            Resolution::Unique {
                address: "a@example.test".to_string()
            }
        );
        assert_eq!(
            directory().resolve("Roch"),
            Resolution::Ambiguous {
                addresses: vec!["b@example.test".to_string(), "r2@example.test".to_string()]
            }
        );
    }

    #[test]
    fn folding_matches_diacritics_and_case() {
        assert_eq!(
            directory().resolve("mécrin"),
            Resolution::Unique {
                address: "m@example.test".to_string()
            }
        );
        assert_eq!(
            directory().resolve("  ROCH   DUPONT "),
            Resolution::Unique {
                address: "b@example.test".to_string()
            }
        );
    }

    #[test]
    fn possessive_names_resolve_to_the_bare_name() {
        assert_eq!(
            directory().resolve("Roch's"),
            Resolution::Ambiguous {
                addresses: vec!["b@example.test".to_string(), "r2@example.test".to_string()]
            }
        );
        assert_eq!(
            directory().resolve("Sarah Smith's"),
            Resolution::Unique {
                address: "a@example.test".to_string()
            }
        );
        // A name that genuinely ends in 's' is untouched by the rule.
        assert_eq!(directory().resolve("Silvas"), Resolution::PassThrough);
    }

    #[test]
    fn addresses_and_unknown_names_pass_through() {
        assert_eq!(
            directory().resolve("roch@example.test"),
            Resolution::PassThrough
        );
        assert_eq!(directory().resolve("Nobody Known"), Resolution::PassThrough);
        assert_eq!(directory().resolve(""), Resolution::PassThrough);
    }

    #[test]
    fn partial_multi_token_names_do_not_first_name_match() {
        // "Roch D" is not a directory name and is not a bare first
        // name: no first-token rescue, pass through as today.
        assert_eq!(directory().resolve("Roch D"), Resolution::PassThrough);
    }

    #[test]
    fn resolution_addresses_expose_every_match() {
        assert_eq!(
            directory().resolve("Roch").addresses(),
            ["b@example.test".to_string(), "r2@example.test".to_string()]
        );
        assert!(directory().resolve("Unknown").addresses().is_empty());
    }

    #[test]
    fn scope_for_passes_raw_values_through_and_empty_means_absent() {
        let dir = directory();
        assert!(dir.scope_for(None).is_empty());
        assert_eq!(
            dir.scope_for(Some("Sarah")),
            vec!["a@example.test".to_string()]
        );
        assert_eq!(
            dir.scope_for(Some("sarah@corp.example")),
            vec!["sarah@corp.example".to_string()]
        );
        assert_eq!(
            dir.scope_for(Some("Roch")),
            vec!["b@example.test".to_string(), "r2@example.test".to_string()]
        );
    }

    #[test]
    fn scope_for_strips_edge_filler_from_router_phrases() {
        let dir = directory();
        // "the urasie address" arrives as one router value; the edges
        // are filler, the middle is the searchable token.
        assert_eq!(
            dir.scope_for(Some("the urasie address")),
            vec!["urasie".to_string()]
        );
        // Filler never strips between name tokens.
        assert_eq!(
            dir.scope_for(Some("the Sarah Smith")),
            vec!["a@example.test".to_string()]
        );
        // A value that is ALL filler names no one.
        assert!(dir.scope_for(Some("the email address")).is_empty());
    }

    #[test]
    fn scope_for_adds_a_squashed_twin_for_space_mangled_addresses() {
        let dir = directory();
        assert_eq!(
            dir.scope_for(Some("ura sie.com")),
            vec!["ura sie.com".to_string(), "urasie.com".to_string()]
        );
        // Names without dots, and true addresses, stay single.
        assert_eq!(
            dir.scope_for(Some("Sarah Smith")),
            vec!["a@example.test".to_string()]
        );
        assert_eq!(
            dir.scope_for(Some("info@urasie.example")),
            vec!["info@urasie.example".to_string()]
        );
    }

    #[test]
    fn reference_words_name_no_correspondent() {
        let dir = directory();
        assert!(dir.scope_for(Some("me")).is_empty());
        assert!(dir.scope_for(Some("myself")).is_empty());
        // Edge reference words strip, the name stays.
        assert_eq!(
            dir.scope_for(Some("me and Sarah")),
            vec!["a@example.test".to_string()]
        );
    }

    #[test]
    fn pseudo_addresses_with_filler_domains_strip_to_the_name() {
        let dir = directory();
        assert_eq!(
            dir.scope_for(Some("urasie.address")),
            vec!["urasie".to_string()]
        );
        // When the stripped name matches the directory, it resolves
        // like any other name.
        assert_eq!(
            dir.scope_for(Some("roch.email")),
            vec!["b@example.test".to_string(), "r2@example.test".to_string()]
        );
        // Real dot-bearing values keep their dots (squashed-twin and
        // domain-phrase paths depend on them).
        assert_eq!(
            dir.scope_for(Some("ura sie.com")),
            vec!["ura sie.com".to_string(), "urasie.com".to_string()]
        );
        // A dotted human name rides with its squashed twin — harmless
        // OR widening.
        assert_eq!(
            dir.scope_for(Some("St. Laurent")),
            vec!["St. Laurent".to_string(), "St.Laurent".to_string()]
        );
    }

    #[test]
    fn display_name_lookup_is_case_insensitive() {
        assert_eq!(
            directory().display_name("B@EXAMPLE.TEST"),
            Some("Roch Dupont")
        );
        assert_eq!(directory().display_name("zz@x.test"), None);
    }

    #[test]
    fn own_names_never_become_contact_names() {
        let dir = Directory::from_rows(
            vec![("b@example.test".to_string(), "Xavier".to_string())],
            vec![
                ("me@x.test".to_string(), "Xavier Saliniere".to_string()),
                ("alt@x.test".to_string(), "Xav".to_string()),
            ],
        );
        assert!(dir.is_own_name("Xavier"));
        assert!(dir.is_own_name("xavier saliniere"));
        assert!(dir.is_own_name("XAV"));
        assert!(!dir.is_own_name("Roch"));
        assert!(!dir.is_own_name("Roch Xavier"));
    }

    #[test]
    fn machine_senders_self_declare_in_many_dialects() {
        for address in [
            "noreply@wise.example",
            "no-reply@mail.example",
            "ne-pas-repondre@france-identite.gouv.fr",
            "advertise-noreply@global.metamail.com",
            "jobs-noreply@linkedin.com",
            "invoice+statements@sedomicilier.fr",
            "upcoming-invoice+acct_1@stripe.com",
            "receipts@deno.com",
            "team@newsletter.bankless.com",
            "service@intl.paypal.example",
        ] {
            assert!(automated_sender(address), "{address}");
        }
        // Humans stay humans — including info@ correspondents.
        for address in [
            "info@urasie.example",
            "anne.latendresse.2026@quebecsolidaire.net",
            "support@monis.rent",
            "hello@duolingo.com",
            "roch@x.test",
        ] {
            assert!(!automated_sender(address), "{address}");
        }
    }

    #[test]
    fn directory_loads_from_a_synced_store_with_facts() {
        let dir = crate::store::testutil::scratch("ask-identity");
        let conn = crate::store::schema::open(&dir.join("anymatter.db")).unwrap();
        let fix = crate::ingest::fixture::build();
        crate::store::sync::sync_with(&conn, &fix.db, 100, 100).unwrap();

        let empty = Directory::load(&conn).unwrap();
        assert_eq!(empty.resolve("Roch"), Resolution::PassThrough);

        crate::store::facts::record_aggregate_facts(
            &conn,
            "test/layer0",
            1,
            &[
                crate::store::facts::Fact {
                    kind: "contact_name".to_string(),
                    subject: "b@example.test".to_string(),
                    predicate: "display_name".to_string(),
                    value: "Roch Dupont".to_string(),
                    status: crate::store::facts::FactStatus::AutoAccepted,
                    evidence: vec![],
                },
                crate::store::facts::Fact {
                    kind: "own_identity".to_string(),
                    subject: "me@x.test".to_string(),
                    predicate: "display_name".to_string(),
                    value: "Xav".to_string(),
                    status: crate::store::facts::FactStatus::AutoAccepted,
                    evidence: vec![],
                },
                // Extraction also files contact facts on the user's own
                // address — load must drop them.
                crate::store::facts::Fact {
                    kind: "contact_name".to_string(),
                    subject: "me@x.test".to_string(),
                    predicate: "display_name".to_string(),
                    value: "Xavier Saliniere".to_string(),
                    status: crate::store::facts::FactStatus::AutoAccepted,
                    evidence: vec![],
                },
            ],
            1_000,
        )
        .unwrap();

        let loaded = Directory::load(&conn).unwrap();
        assert_eq!(
            loaded.resolve("Roch"),
            Resolution::Unique {
                address: "b@example.test".to_string()
            }
        );
        assert_eq!(loaded.display_name("b@example.test"), Some("Roch Dupont"));
        assert_eq!(
            loaded.own(),
            &[("me@x.test".to_string(), "Xav".to_string())]
        );
        // The user is not their own correspondent.
        assert_eq!(loaded.display_name("me@x.test"), None);
        assert_eq!(loaded.resolve("Xavier Saliniere"), Resolution::PassThrough);
        drop(conn);
        drop(fix);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
