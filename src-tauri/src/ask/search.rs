use crate::ask::executor;
use crate::ask::identity;
use crate::ask::router::{Action, Mailbox, RouterDecision};
use crate::ask::router_call::HitOrder;
use crate::ask::{HIT_LIMIT, LISTING_HIT_LIMIT};

pub(crate) fn action_label(action: Action) -> &'static str {
    match action {
        Action::None => "none",
        Action::Search => "search",
        Action::Counts => "counts",
        Action::Senders => "senders",
        Action::Facts => "facts",
    }
}

pub(crate) fn mailbox_label(mailbox: Mailbox) -> &'static str {
    match mailbox {
        Mailbox::Any => "any",
        Mailbox::Inbox => "inbox",
        Mailbox::Sent => "sent",
    }
}

pub(crate) fn order_label(order: crate::ask::router::Order) -> &'static str {
    match order {
        crate::ask::router::Order::Recent => "recent",
    }
}

/// Conversations are chronological, listings sender-diverse, every other search newest-first.
pub(crate) fn hit_order(listing: bool, thread_shaped: bool) -> HitOrder {
    if thread_shaped {
        HitOrder::Conversation
    } else if listing {
        HitOrder::Listing
    } else {
        HitOrder::Newest
    }
}

/// Resolve the router's named sender/to against the directory into
/// address scopes (raw values pass through when unresolved).
pub(crate) fn scopes_for(
    directory: &identity::Directory,
    decision: &RouterDecision,
) -> executor::ContactScopes {
    executor::ContactScopes {
        senders: directory.scope_for(decision.sender.as_deref()),
        recipients: directory.scope_for(decision.to.as_deref()),
    }
}

/// "Mail I sent" from anyone but the user is a router field mix-up: sent mail is FROM the user,
/// TO the contact — when the sent mailbox is scoped and the named sender is not an own address,
/// the contact belongs on the recipient side.
pub(crate) fn swap_misfiled_sent_sender(
    scopes: &mut executor::ContactScopes,
    mailbox: crate::ask::router::Mailbox,
    own_addresses: &[String],
) {
    let sender_is_own = scopes.senders.iter().any(|sender| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(sender))
    });
    if mailbox == crate::ask::router::Mailbox::Sent
        && !scopes.senders.is_empty()
        && scopes.recipients.is_empty()
        && !sender_is_own
    {
        scopes.recipients = std::mem::take(&mut scopes.senders);
    }
}

/// When the router fills BOTH fields it often names the user as the sender: a persona name (or
/// redundant own address) ANDs the query to zero beside an already named recipient. A
/// recipient-side own filter is also redundant ("to me" is the mailbox's business); standalone,
/// an own sender scope stays — it means "from my alt address".
pub(crate) fn drop_redundant_own_scopes(
    scopes: &mut executor::ContactScopes,
    directory: &identity::Directory,
    own_addresses: &[String],
) {
    if scopes.recipients.is_empty() {
        return;
    }
    let is_own = |value: &str| {
        own_addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(value))
            || directory.own().iter().any(|(address, name)| {
                address.eq_ignore_ascii_case(value) || name.eq_ignore_ascii_case(value)
            })
    };
    scopes.senders.retain(|sender| !is_own(sender));
    scopes.recipients.retain(|recipient| !is_own(recipient));
}

fn listing_or_default(decision: &RouterDecision, scopes: &executor::ContactScopes) -> u32 {
    if executor::is_listing_decision(decision, scopes) {
        LISTING_HIT_LIMIT
    } else {
        HIT_LIMIT
    }
}

/// Contact-scoped search with a degradation ladder for router noise: incidental terms drop when
/// the result is empty AND some real filter remains; a bare keyword search that finds nothing
/// keeps its honest "no match". A FABRICATED address (local part equal to the domain label)
/// relaxes to that name.
pub(crate) fn search_with_term_fallback(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    scopes: &executor::ContactScopes,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    // The flag reports whether the hits came from the sender-diverse listing path — the card
    // header must describe the retrieval that actually ran; the term-drop retry turns a scoped
    // query into a listing mid-ladder.
    let limit_for = |d: &RouterDecision| listing_or_default(d, scopes);
    let outcome = executor::search_decision(
        conn,
        decision,
        scopes,
        now_unix,
        limit_for(decision),
        query_vector,
    )?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    let has_contact = !(scopes.senders.is_empty() && scopes.recipients.is_empty());
    let meaningful_retry = has_contact
        || decision.mailbox != crate::ask::router::Mailbox::Any
        || decision.unread_only
        || decision.since_days.is_some();
    if decision.terms.is_empty() || !meaningful_retry {
        return Ok((outcome, executor::is_listing_decision(decision, scopes)));
    }
    // The retry rungs drop the terms, so the vector arm has no topic
    // text — they run keyword/listing shaped exactly as before.
    let relaxed = RouterDecision {
        terms: Vec::new(),
        ..decision.clone()
    };
    let listing = executor::is_listing_decision(&relaxed, scopes);
    let outcome =
        executor::search_decision(conn, &relaxed, scopes, now_unix, limit_for(&relaxed), None)?;
    if !outcome.hits.is_empty() {
        return Ok((outcome, listing));
    }
    let loosened = defabricated_scopes(scopes);
    if loosened.senders != scopes.senders || loosened.recipients != scopes.recipients {
        return executor::search_decision(
            conn,
            &relaxed,
            &loosened,
            now_unix,
            limit_for(&relaxed),
            None,
        )
        .map(|outcome| (outcome, listing));
    }
    Ok((outcome, listing))
}
/// "name@name.tld" is the router inventing an address from a bare
/// name; the name itself is what the question used.
fn defabricated_scopes(scopes: &executor::ContactScopes) -> executor::ContactScopes {
    fn defabricate(values: &[String]) -> Vec<String> {
        values
            .iter()
            .map(|value| match value.split_once('@') {
                Some((local, domain))
                    if !local.is_empty()
                        && local
                            .eq_ignore_ascii_case(domain.split('.').next().unwrap_or_default()) =>
                {
                    local.to_string()
                }
                _ => value.clone(),
            })
            .collect()
    }
    executor::ContactScopes {
        senders: defabricate(&scopes.senders),
        recipients: defabricate(&scopes.recipients),
    }
}

/// Conversation retrieval with a router-rescue ladder: a lost contact is mined from the
/// decision's terms; a name-like term scopes the thread via involvement matching; an empty mined
/// thread falls through to the ordinary term search, so topic-shaped questions never regress.
pub(crate) fn conversation_retrieval(
    conn: &rusqlite::Connection,
    decision: &RouterDecision,
    directory: &identity::Directory,
    scopes: &executor::ContactScopes,
    now_unix: i64,
    query_vector: Option<&[f32]>,
) -> Result<(executor::SearchOutcome, bool), rusqlite::Error> {
    let mut conv_scopes = executor::ContactScopes {
        senders: scopes.senders.clone(),
        recipients: scopes.recipients.clone(),
    };
    if conv_scopes.senders.is_empty() && conv_scopes.recipients.is_empty() {
        for term in &decision.terms {
            let mined = directory.scope_for(Some(term));
            if !mined.is_empty() {
                conv_scopes.senders = mined;
                break;
            }
        }
    }
    if !conv_scopes.senders.is_empty() || !conv_scopes.recipients.is_empty() {
        let hits = executor::conversation_hits(conn, &conv_scopes)?;
        if !hits.is_empty() {
            // A conversation is the whole retrieval — its hit list is
            // the match count, not a truncation of a wider set.
            let total = hits.len();
            return Ok((
                executor::SearchOutcome {
                    hits,
                    total_matched: total,
                },
                true,
            ));
        }
    }
    search_with_term_fallback(conn, decision, scopes, now_unix, query_vector)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misfiled_sent_sender_moves_to_recipients() {
        let contact = vec!["info@zorbia.example".to_string()];
        let own = vec!["me@x.test".to_string()];

        // The router filed the contact as sender inside the sent
        // mailbox: the contact moves to the recipient side.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, contact);

        // The user's own address as sender is legitimate ("what did I send from my alt address") and stays.
        let mut scopes = executor::ContactScopes {
            senders: vec!["me@x.test".to_string()],
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, vec!["me@x.test".to_string()]);

        // Outside the sent mailbox, a contact as sender is "mail from them" and is untouched.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: Vec::new(),
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Any, &own);
        assert_eq!(scopes.senders, contact);

        // An explicit recipient already names the contact: no swap.
        let mut scopes = executor::ContactScopes {
            senders: contact.clone(),
            recipients: vec!["other@x.test".to_string()],
        };
        swap_misfiled_sent_sender(&mut scopes, crate::ask::router::Mailbox::Sent, &own);
        assert_eq!(scopes.senders, contact);
    }

    #[test]
    fn redundant_own_scopes_drop_only_beside_a_recipient() {
        let own = vec!["me@x.test".to_string()];
        let directory = crate::ask::identity::Directory::from_rows(
            Vec::new(),
            vec![("me@x.test".to_string(), "Lex Person".to_string())],
        );

        // Router filled both fields: the user as sender (by persona
        // name) AND the contact as recipient. The own side drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: vec!["info@zorbia.example".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert!(scopes.senders.is_empty());
        assert_eq!(scopes.recipients, vec!["info@zorbia.example".to_string()]);

        // An own recipient ("did zorbia write to me") drops too.
        let mut scopes = executor::ContactScopes {
            senders: vec!["info@zorbia.example".to_string()],
            recipients: vec!["me@x.test".to_string()],
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["info@zorbia.example".to_string()]);
        assert!(scopes.recipients.is_empty());

        // Standalone, an own sender scope stays ("from my alt address"). With no recipient, nothing drops.
        let mut scopes = executor::ContactScopes {
            senders: vec!["Lex Person".to_string()],
            recipients: Vec::new(),
        };
        drop_redundant_own_scopes(&mut scopes, &directory, &own);
        assert_eq!(scopes.senders, vec!["Lex Person".to_string()]);
    }
}
