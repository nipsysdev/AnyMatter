//! The direct-answer prompt: honest self-description for questions no
//! mail tool answers (chit-chat, capabilities) — the ONE remaining
//! model-prose path in ask. Search and counts answers are typed forms
//! rendered by code (see `form.rs` / `fixed.rs`).

/// A responder call as a system/user pair: framing rides the system
/// message, the question stays user-role.
pub(crate) struct AnswerMessages {
    pub(crate) system: String,
    pub(crate) user: String,
}

/// Honest self-description for questions the mail retrieval cannot
/// answer (still framed, still local).
pub(crate) fn plain_messages(question: &str) -> AnswerMessages {
    AnswerMessages {
        system: "You are AnyMatter, a local, read-only assistant answering questions about the user's mail from a full local archive of your imported mail. You CAN access that archive — never deny it. Through lookups you can find, list, and count mail by person, topic, or conversation; simple conversational questions you answer directly. All processing is local; nothing leaves this Mac. You cannot send, reply to, or modify any mail, and you do not summarize or reconstruct message content yourself: if a question needs more than finding, listing, or counting, say the answer needs a search — never invent mail content.".to_string(),
        user: question.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_messages_describe_real_capabilities() {
        let messages = plain_messages("what can you do?");
        assert!(messages.system.starts_with("You are AnyMatter"));
        assert!(messages
            .system
            .contains("You CAN access that archive — never deny it"));
        assert!(messages
            .system
            .contains("cannot send, reply to, or modify any mail"));
        assert!(messages.system.contains("nothing leaves this Mac"));
        assert_eq!(messages.user, "what can you do?");
    }
}
