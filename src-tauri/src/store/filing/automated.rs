//! Human-vs-automated header sniff: a pure scheduling hint for the
//! filing pipeline's lane ordering (human conversations before
//! automated ones). Seven ordered rules, first match wins; a missing
//! header is absent and its rule falls through. The verdict is never
//! persisted and never a classification record — the classification
//! layer owns that decision independently of this hint.

/// Header inputs for one message's human/automated sniff.
///
/// Field values are raw header values (or address localparts); header
/// lookup is the caller's job, case-insensitive by nature. Value
/// comparison here is case-insensitive, and an empty or
/// whitespace-only value counts as absent. `None`/`false` means the
/// header is not available — every rule keyed on it falls through.
///
/// Per-origin availability, per the store audit:
///
/// * Mirrored Apple Mail rows (`store/sync.rs` upsert): the mirror
///   captures no RFC headers at all. The only sniff input derivable
///   from a stored mirrored row is `from_local` (localpart of
///   `messages.sender`); rules 1-5 and the Return-Path half of rule 6
///   can never fire for mirrored rows. That recall gap is accepted —
///   a missed automated mail merely gets human scheduling priority.
/// * mbox-imported rows: the import parser sees the full RFC 5322
///   bytes (every header present in the source), but
///   `import/parse.rs` keeps only the mirror-parity fields, so stored
///   import rows today also expose `from_local` only. A later wave
///   can populate every field of this struct from the import source.
#[derive(Debug, Clone, Default)]
pub struct MailHeaders<'a> {
    /// `Auto-Submitted` value (RFC 3834), e.g. `auto-generated`.
    pub auto_submitted: Option<&'a str>,
    /// `List-Id` value (RFC 2919); presence alone is the signal.
    pub list_id: Option<&'a str>,
    /// `List-Unsubscribe` value (RFC 2369/8058); presence alone is
    /// the signal.
    pub list_unsubscribe: Option<&'a str>,
    /// `Precedence` value; only `bulk`, `junk`, `list` count.
    pub precedence: Option<&'a str>,
    /// Full `Content-Type` value; only `multipart/report` counts.
    pub content_type: Option<&'a str>,
    /// Any `X-Autoreply` header present.
    pub x_autoreply: bool,
    /// Any `X-Autorespond` header present.
    pub x_autorespond: bool,
    /// Any `X-Loop` header present.
    pub x_loop: bool,
    /// Localpart of the `Return-Path` address.
    pub return_path_local: Option<&'a str>,
    /// Localpart of the `From` address.
    pub from_local: Option<&'a str>,
}

/// True when the message sniffs machine-sent. Pure; the first
/// matching rule wins, else human.
pub fn is_automated(h: &MailHeaders) -> bool {
    if let Some(v) = value(h.auto_submitted) {
        // RFC 3834: an explicit "no" means human-sent — fall through.
        if !v.eq_ignore_ascii_case("no") {
            return true;
        }
    }
    if value(h.list_id).is_some() {
        return true;
    }
    if value(h.list_unsubscribe).is_some() {
        return true;
    }
    if value(h.precedence).is_some_and(|v| {
        v.eq_ignore_ascii_case("bulk")
            || v.eq_ignore_ascii_case("junk")
            || v.eq_ignore_ascii_case("list")
    }) {
        return true;
    }
    if value(h.content_type).is_some_and(is_multipart_report)
        || h.x_autoreply
        || h.x_autorespond
        || h.x_loop
    {
        return true;
    }
    if [h.return_path_local, h.from_local]
        .into_iter()
        .filter_map(value)
        .any(is_machine_localpart)
    {
        return true;
    }
    false
}

/// Trimmed, non-empty header value; empty or whitespace-only is
/// absent.
fn value(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|v| !v.is_empty())
}

/// `multipart/report` followed by end, `;`, or parameter whitespace —
/// a longer subtype such as `multipart/reports` must not match.
fn is_multipart_report(content_type: &str) -> bool {
    let lower = content_type.to_ascii_lowercase();
    lower.strip_prefix("multipart/report").is_some_and(|rest| {
        rest.is_empty() || rest.starts_with(';') || rest.starts_with(char::is_whitespace)
    })
}

/// `mailer-daemon`, `postmaster`, or a `no` + optional single char +
/// `reply` localpart (the `^no.?reply@` shape anchored at both ends),
/// case-insensitive.
fn is_machine_localpart(local: &str) -> bool {
    if local.eq_ignore_ascii_case("mailer-daemon") || local.eq_ignore_ascii_case("postmaster") {
        return true;
    }
    let lower = local.to_ascii_lowercase();
    lower == "noreply" || (lower.len() == 8 && lower.starts_with("no") && lower.ends_with("reply"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case {
        name: &'static str,
        headers: MailHeaders<'static>,
        automated: bool,
    }

    fn case(
        name: &'static str,
        automated: bool,
        tweak: impl FnOnce(&mut MailHeaders<'static>),
    ) -> Case {
        let mut headers = MailHeaders::default();
        tweak(&mut headers);
        Case {
            name,
            headers,
            automated,
        }
    }

    #[test]
    fn seven_rules_first_match_wins() {
        let table = vec![
            // Rule 1: Auto-Submitted present and value != "no".
            case("auto-submitted auto-generated", true, |h| {
                h.auto_submitted = Some("auto-generated");
            }),
            case("auto-submitted with comment", true, |h| {
                h.auto_submitted = Some("auto-replied (vacation notice)");
            }),
            case("auto-submitted whitespace-padded", true, |h| {
                h.auto_submitted = Some("  auto-sent  ");
            }),
            case("auto-submitted no falls through", false, |h| {
                h.auto_submitted = Some("no");
            }),
            case("auto-submitted No falls through", false, |h| {
                h.auto_submitted = Some("No");
            }),
            case("auto-submitted NO falls through", false, |h| {
                h.auto_submitted = Some("NO");
            }),
            case("auto-submitted empty is absent", false, |h| {
                h.auto_submitted = Some("");
            }),
            case("auto-submitted whitespace-only is absent", false, |h| {
                h.auto_submitted = Some("   ");
            }),
            // Rule 1 declines, rule 2 fires.
            case("auto-submitted no plus list-id", true, |h| {
                h.auto_submitted = Some("no");
                h.list_id = Some("<acme.announce.example.test>");
            }),
            // Rule 2: List-Id presence.
            case("list-id present", true, |h| {
                h.list_id = Some("<acme.announce.example.test>");
            }),
            case("list-id empty is absent", false, |h| {
                h.list_id = Some("");
            }),
            // Rule 3: List-Unsubscribe presence.
            case("list-unsubscribe present", true, |h| {
                h.list_unsubscribe = Some("<https://news.example.test/unsub?u=1>");
            }),
            case("list-unsubscribe empty is absent", false, |h| {
                h.list_unsubscribe = Some("");
            }),
            // Rule 4: Precedence in {bulk, junk, list}.
            case("precedence bulk", true, |h| {
                h.precedence = Some("bulk");
            }),
            case("precedence Bulk ci", true, |h| {
                h.precedence = Some("Bulk");
            }),
            case("precedence JUNK ci", true, |h| {
                h.precedence = Some("JUNK");
            }),
            case("precedence list", true, |h| {
                h.precedence = Some("list");
            }),
            case("precedence first-class", false, |h| {
                h.precedence = Some("first-class");
            }),
            case("precedence empty is absent", false, |h| {
                h.precedence = Some("");
            }),
            // Rule 5: multipart/report Content-Type or X-headers.
            case("content-type multipart report with params", true, |h| {
                h.content_type = Some("multipart/report; report-type=delivery-status; boundary=b1");
            }),
            case("content-type Multipart/Report ci", true, |h| {
                h.content_type = Some("Multipart/Report");
            }),
            case("content-type multipart mixed", false, |h| {
                h.content_type = Some("multipart/mixed");
            }),
            case("content-type text plain", false, |h| {
                h.content_type = Some("text/plain; charset=utf-8");
            }),
            case("content-type longer subtype does not match", false, |h| {
                h.content_type = Some("multipart/reports");
            }),
            case("x-autoreply alone", true, |h| {
                h.x_autoreply = true;
            }),
            case("x-autorespond alone", true, |h| {
                h.x_autorespond = true;
            }),
            case("x-loop alone", true, |h| {
                h.x_loop = true;
            }),
            // Rule 6: machine sender localparts.
            case("from mailer-daemon", true, |h| {
                h.from_local = Some("mailer-daemon");
            }),
            case("from MAILER-DAEMON ci", true, |h| {
                h.from_local = Some("MAILER-DAEMON");
            }),
            case("return-path postmaster", true, |h| {
                h.return_path_local = Some("postmaster");
            }),
            case("return-path Postmaster ci", true, |h| {
                h.return_path_local = Some("Postmaster");
            }),
            case("from noreply", true, |h| {
                h.from_local = Some("noreply");
            }),
            case("from no-reply", true, |h| {
                h.from_local = Some("no-reply");
            }),
            case("from no_reply any single separator", true, |h| {
                h.from_local = Some("no_reply");
            }),
            case("from No-Reply ci", true, |h| {
                h.from_local = Some("No-Reply");
            }),
            case("from notreply separator is any char", true, |h| {
                h.from_local = Some("notreply");
            }),
            case("from xxnoreply start-anchored", false, |h| {
                h.from_local = Some("xxnoreply");
            }),
            case("from noreplynews end-anchored", false, |h| {
                h.from_local = Some("noreplynews");
            }),
            case("from newsletter", false, |h| {
                h.from_local = Some("newsletter");
            }),
            case("empty localparts are absent", false, |h| {
                h.return_path_local = Some("");
                h.from_local = Some("");
            }),
            // Rule 1 declines, rules 2-5 absent, rule 6 fires.
            case("auto-submitted no plus mailer-daemon from", true, |h| {
                h.auto_submitted = Some("no");
                h.from_local = Some("mailer-daemon");
            }),
            // Rule 7: everything absent or empty.
            case("all absent is human", false, |_| {}),
            case("all empty-string is human", false, |h| {
                h.auto_submitted = Some("");
                h.list_id = Some("");
                h.list_unsubscribe = Some("");
                h.precedence = Some("");
                h.content_type = Some("");
                h.return_path_local = Some("");
                h.from_local = Some("");
            }),
        ];
        for c in table {
            assert_eq!(is_automated(&c.headers), c.automated, "case: {}", c.name);
        }
    }
}
