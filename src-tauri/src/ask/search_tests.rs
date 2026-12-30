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
