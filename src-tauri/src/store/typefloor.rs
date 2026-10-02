//! Deterministic type floor: the closed-set type categories a pure
//! function can prove from captured headers, subject, and body —
//! everything the rules settle lands before the model stage runs.
//! The residue goes to the model as-is: `personal` is the model's
//! catch-all and is never a rules verdict, and `receipt` /
//! `notification` have no deterministic signal by design.
//!
//! Layer lifecycle: a `derivation.typefloor` meta stamp follows the
//! store's wholesale stamp law (Seed/Wipe/Keep — see
//! `store/rebuild`), and [`sweep_typefloor`] restamps every message
//! in one transaction. Both ingestion origins stamp at sniff time
//! instead of waiting for a sweep — the Apple body pass and the mbox
//! import write the floor beside their sniff capture, so a fresh
//! message carries its rules verdict immediately.
//!
//! Every write follows the ledger's precedence law (user > rules >
//! model): a user pointer is never displaced and gets no history
//! row, an identical rules pointer is left alone so re-derivation
//! stays idempotent, and a displaced model pointer keeps its history
//! (history is append-only).
//!
//! PRIVACY: log lines carry counts only — never subjects, headers,
//! bodies, or the categories derived from them.

use rusqlite::{params, Connection, OptionalExtension};

use crate::store::filing::automated::SniffHeaders;
use crate::store::ledger::{set_classification_tx, ClassificationKind, ClassificationSource};
use crate::store::now_unix_ms;

/// Version of the type-floor derivation as a set; the stamp law in
/// `store/rebuild` owns the lifecycle (Seed at 1, Wipe on older or
/// unparseable, Keep on newer — a downgrade serves as-is).
pub(crate) const TYPE_FLOOR_DERIVATION_VERSION: u64 = 1;

const POINTER_PROBE_SQL: &str =
    "SELECT category, source FROM classification_current WHERE message_id = ?1 AND kind = 'type'";

const POINTER_DELETE_SQL: &str =
    "DELETE FROM classification_current WHERE message_id = ?1 AND kind = 'type' AND source = 'rules'";

/// The `x_auto_flags` bits that prove an autoreply: X-Autoreply (1)
/// and X-Autorespond (2) — X-Loop (4) is a mailing-list
/// loop-prevention header (Majordomo/procmail), never an autoreply
/// marker.
const X_AUTO_AUTOREPLY_MASK: i64 = 1 | 2;

/// The floor rules. Pure and exhaustive — first match wins in
/// exactly this order (the order is the contract):
///
/// 1. `bounce` — machine-bounce localpart (`mailer-daemon`,
///    `postmaster`) or a `multipart/report` content type
/// 2. `verification-code` — subject pair: a STRONG code-
///    announcement keyword AND a code token co-occur in the
///    subject alone ([`otp_subject_pair`])
/// 3. `calendar` — `text/calendar` content type
/// 4. `mailing-list` — List-Id present
/// 5. `newsletter` — List-Unsubscribe present, or a bulk/junk/list
///    Precedence, and the subject carries no STRONG subject-scan
///    phrase (a subject announcing a code is never a promo — the
///    mail falls through to the body pair at rule 6)
/// 6. `verification-code` — body pair: the keyword and token
///    co-occur in the body alone ([`otp_body_pair`]) — the
///    soft/expiry shapes count only here, and the possessive weak
///    leads must share a sentence with the token
/// 7. `auto-reply` — Auto-Submitted present and not "no", or an
///    X-Autoreply/X-Autorespond header, and no List-Id present
///    (the List-Id gate is redundant behind rule 4 but kept as
///    defense)
///
/// `None` is the residue: no deterministic signal, the model stage
/// owns the verdict.
///
/// Why this order: a DSN quotes the original subject, so bounce
/// outranks the subject pair; a subject that IS a code
/// announcement is decisive even on auto-submitted or
/// list-bearing mail, so the subject pair sits at 2 — and only
/// the strong announcement phrases carry it, because promo
/// subjects bear soft code shapes ("Votre code SAVE20 expire
/// bientôt") and pin shapes ("PIN your style — SAVE20") under
/// their unsubscribe headers; the same phrase presence skips the
/// newsletter rule, so an ESP 2FA mail under List-Unsubscribe
/// falls through to the body pair instead of typing newsletter
/// stickily; promo bodies
/// carry code-shaped text ("your code expires" beside SAVE20), so
/// the body pair sits below the list rules; corpus and ESP OTP
/// mail carries Auto-Submitted, so the body pair sits above
/// auto-reply; auto-reply is the residual machine-header type —
/// last.
pub(crate) fn floor_type(
    sniff: Option<&SniffHeaders>,
    subject: Option<&str>,
    body: Option<&str>,
) -> Option<&'static str> {
    if let Some(sniff) = sniff {
        let bounce_sender = [
            sniff.return_path_local.as_deref(),
            sniff.from_local.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|local| {
            local.eq_ignore_ascii_case("mailer-daemon") || local.eq_ignore_ascii_case("postmaster")
        });
        if bounce_sender || content_type_is(sniff.content_type.as_deref(), "multipart/report") {
            return Some("bounce");
        }
    }
    if otp_subject_pair(subject) {
        return Some("verification-code");
    }
    if let Some(sniff) = sniff {
        if content_type_is(sniff.content_type.as_deref(), "text/calendar") {
            return Some("calendar");
        }
        if present(sniff.list_id.as_deref()) {
            return Some("mailing-list");
        }
        let bulk_precedence = sniff
            .precedence
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| {
                value.eq_ignore_ascii_case("bulk")
                    || value.eq_ignore_ascii_case("junk")
                    || value.eq_ignore_ascii_case("list")
            });
        if (present(sniff.list_unsubscribe.as_deref()) || bulk_precedence)
            && !carries_strong_subject_phrase(subject)
        {
            return Some("newsletter");
        }
    }
    if otp_body_pair(body) {
        return Some("verification-code");
    }
    if let Some(sniff) = sniff {
        let auto_submitted = sniff
            .auto_submitted
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let x_auto_bits = (sniff.x_autoreply as i64)
            | ((sniff.x_autorespond as i64) << 1)
            | ((sniff.x_loop as i64) << 2);
        if (auto_submitted.is_some_and(|value| !value.eq_ignore_ascii_case("no"))
            || x_auto_bits & X_AUTO_AUTOREPLY_MASK != 0)
            && !present(sniff.list_id.as_deref())
        {
            return Some("auto-reply");
        }
    }
    None
}

/// The strong code-announcement phrases of the body scan (rule 6):
/// identity-shaped enough to fire without the weak leads' sentence
/// rule. "pin" lives here — a body "Your PIN is 9931" is a code
/// mail.
const STRONG_KEYWORDS: [&str; 16] = [
    "verification code",
    "security code",
    "login code",
    "sign-in code",
    "one-time code",
    "one time code",
    "passcode",
    "otp",
    "pin",
    "bestätigungscode",
    "sicherheitscode",
    "code de vérification",
    "code de verification",
    "code de sécurité",
    "code de securite",
    "code de confirmation",
];

/// The subject scan's strong set: the body set minus "pin" — a
/// promo subject ("PIN your style — SAVE20" under List-Unsubscribe)
/// is exactly the mail the strong-only subject narrowing exists to
/// keep out of rule 2.
const STRONG_SUBJECT_KEYWORDS: [&str; 15] = [
    "verification code",
    "security code",
    "login code",
    "sign-in code",
    "one-time code",
    "one time code",
    "passcode",
    "otp",
    "bestätigungscode",
    "sicherheitscode",
    "code de vérification",
    "code de verification",
    "code de sécurité",
    "code de securite",
    "code de confirmation",
];

/// Soft expiry and request shapes: body-scan only, same-text
/// locality. A subject bearing only these is the promo shape
/// ("Votre code SAVE20 expire bientôt"), not a code announcement.
const SOFT_BODY_KEYWORDS: [&str; 3] = ["code expires", "request this code", "code expire"];

/// The possessive weak leads of French, German, and English code
/// prose: ordinary text carries them freely ("votre code postal",
/// "the code is simple"), so they demand sentence-level
/// co-occurrence with the token.
const WEAK_KEYWORDS: [&str; 3] = ["votre code", "ihr code", "code is"];

/// One text on its own carries both a code keyword and a code
/// token — the shared shape of the two verification-code rules. A
/// keyword in one text plus a token in the other is the
/// household/promo shape ("The code is on the fridge" over a body
/// with an unrelated number), not an OTP mail. One lowercased copy
/// of the carrying text for the keyword search (matched as a
/// delimited phrase, never inside a longer word); the lowercase is
/// full-Unicode so accented keywords ("VÉRIFICATION") fold too;
/// the token scan is allocation-free and runs first. Hand-rolled,
/// no regex.
fn keyword_token_pair(text: Option<&str>, keywords: &[&str]) -> bool {
    text.is_some_and(|t| {
        token_in_text(t) && {
            let lower = t.to_lowercase();
            keywords
                .iter()
                .any(|keyword| contains_delimited(&lower, keyword))
        }
    })
}

/// Rule 2's scan: a strong phrase and a token in the subject
/// alone. Soft and weak shapes never carry it, and neither does
/// "pin".
fn otp_subject_pair(subject: Option<&str>) -> bool {
    keyword_token_pair(subject, &STRONG_SUBJECT_KEYWORDS)
}

/// The subject names a code — a strong subject-scan phrase, token
/// or not: never a promo, so rule 5's newsletter verdict steps
/// aside and the body pair at rule 6 decides.
fn carries_strong_subject_phrase(subject: Option<&str>) -> bool {
    subject.is_some_and(|s| {
        let lower = s.to_lowercase();
        STRONG_SUBJECT_KEYWORDS
            .iter()
            .any(|keyword| contains_delimited(&lower, keyword))
    })
}

/// Rule 6's scan: any keyword and a token in the body alone — a
/// strong phrase, a body-only soft shape, or a weak lead sharing
/// a sentence with the token.
fn otp_body_pair(body: Option<&str>) -> bool {
    keyword_token_pair(body, &STRONG_KEYWORDS)
        || keyword_token_pair(body, &SOFT_BODY_KEYWORDS)
        || weak_pair_shares_sentence(body)
}

/// The weak leads fire only inside one matching unit with the
/// token: the splitter breaks on `.?!;` and newlines and trims — a
/// '.' between two digits is a decimal, never a sentence end — and
/// a sentence ending in ':' takes the following sentence into its
/// unit, so the French HTML-OTP shape "Votre code :\n582 914"
/// fires while "votre code postal sera envoyé. Le dossier porte le
/// numéro 4471." does not.
fn weak_pair_shares_sentence(body: Option<&str>) -> bool {
    body.is_some_and(|t| {
        weak_pair_sentences(t)
            .iter()
            .any(|sentence| keyword_token_pair(Some(sentence.as_str()), &WEAK_KEYWORDS))
    })
}

/// The weak-pair matching units: raw sentence parts (decimal dots
/// protected), trimmed, empties dropped, each colon-ended part
/// joined with the part after it. The join chains — a label stack
/// ("Label:\nSous-label:\n582 914") feeds one unit.
fn weak_pair_sentences(text: &str) -> Vec<String> {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        let decimal_dot = ch == '.'
            && idx > 0
            && bytes[idx - 1].is_ascii_digit()
            && bytes.get(idx + 1).is_some_and(|b| b.is_ascii_digit());
        if !decimal_dot && matches!(ch, '.' | '?' | '!' | ';' | '\n') {
            parts.push(&text[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    parts.push(&text[start..]);
    let mut sentences: Vec<String> = Vec::new();
    for part in parts
        .iter()
        .copied()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match sentences.last_mut() {
            Some(prev) if prev.ends_with(':') => {
                prev.push(' ');
                prev.push_str(part);
            }
            _ => sentences.push(part.to_string()),
        }
    }
    sentences
}

/// The phrase appears with non-alphanumeric characters (or the string
/// edge) at both ends — the same bounded-run rule the token scanner
/// applies, so "hotpot" never carries "otp" and "encode is" never
/// carries anything.
fn contains_delimited(lower: &str, keyword: &str) -> bool {
    let mut from = 0;
    while let Some(found) = lower[from..].find(keyword) {
        let start = from + found;
        let end = start + keyword.len();
        let bounded_before = lower[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let bounded_after = lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if bounded_before && bounded_after {
            return true;
        }
        from = start + 1;
    }
    false
}

/// A code token exists in the text: a standalone run of 4-8 ASCII
/// digits and uppercase letters with at least one digit (never
/// inside a longer alphanumeric run), or the split shape — two
/// three-digit runs joined by a single space or hyphen.
fn token_in_text(text: &str) -> bool {
    let mut run_start = 0usize;
    let mut run_len = 0usize;
    let mut in_run = false;
    // Split-shape state: whether the previous run was exactly three
    // digits and the gap to the next run a single join character.
    let mut prev_three_digits = false;
    let mut single_join_gap = false;
    for (idx, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            if !in_run {
                run_start = idx;
                run_len = 0;
                in_run = true;
            }
            run_len += 1;
        } else if in_run {
            let run = &text[run_start..idx];
            if standalone_code(run, run_len)
                || (prev_three_digits && single_join_gap && three_ascii_digits(run, run_len))
            {
                return true;
            }
            prev_three_digits = three_ascii_digits(run, run_len);
            single_join_gap = matches!(ch, ' ' | '-');
            in_run = false;
        } else {
            // A second non-alphanumeric: the gap is no longer one
            // join character.
            single_join_gap = false;
        }
    }
    if in_run {
        let run = &text[run_start..];
        standalone_code(run, run_len)
            || (prev_three_digits && single_join_gap && three_ascii_digits(run, run_len))
    } else {
        false
    }
}

fn standalone_code(run: &str, len: usize) -> bool {
    (4..=8).contains(&len)
        && run
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && run.bytes().any(|b| b.is_ascii_digit())
        && !bare_year(run, len)
}

/// A bare 4-digit run in 19xx/20xx is a year ("renewed for 2024"),
/// not a code — the same year shape the occasion stem-stripper
/// uses. Longer runs containing those digits still pass.
fn bare_year(run: &str, len: usize) -> bool {
    len == 4
        && run.bytes().all(|b| b.is_ascii_digit())
        && (run.starts_with("19") || run.starts_with("20"))
}

fn three_ascii_digits(run: &str, len: usize) -> bool {
    len == 3 && run.bytes().all(|b| b.is_ascii_digit())
}

/// A Content-Type value names this MIME type: the value starts with
/// it case-insensitively and ends there or continues with a
/// parameter (`;` or whitespace) — a longer subtype must not match.
fn content_type_is(value: Option<&str>, mime_type: &str) -> bool {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    match strip_prefix_ci(value, mime_type) {
        Some(rest) => {
            rest.is_empty() || rest.starts_with(';') || rest.starts_with(char::is_whitespace)
        }
        None => false,
    }
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    if value.len() < prefix.len() || !value.is_char_boundary(prefix.len()) {
        return None;
    }
    value[..prefix.len()]
        .eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

fn present(value: Option<&str>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty())
}

/// Restamp every message's type floor in ONE transaction with
/// prepared statements. A computed category lands through the
/// precedence law (user pointers untouched, identical rules pointers
/// not rewritten); a rules pointer whose rule stopped firing is
/// deleted while its history rows stay. Returns the number of
/// pointers written (inserts and updates — not deletes, not skips).
pub(crate) fn sweep_typefloor(conn: &Connection) -> rusqlite::Result<u64> {
    let now = now_unix_ms();
    let tx = conn.unchecked_transaction()?;
    let mut written = 0u64;
    {
        let mut select = tx.prepare(
            "SELECT m.message_id, m.subject, m.body_text,
                    s.auto_submitted, s.list_id, s.list_unsubscribe, s.precedence,
                    s.content_type, s.x_auto_flags, s.return_path_local, s.from_local
               FROM messages m
               LEFT JOIN message_sniff_headers s ON s.message_id = m.message_id",
        )?;
        let mut probe = tx.prepare(POINTER_PROBE_SQL)?;
        let mut delete = tx.prepare(POINTER_DELETE_SQL)?;
        let mut rows = select.query([])?;
        while let Some(row) = rows.next()? {
            let message_id: i64 = row.get(0)?;
            let subject: Option<String> = row.get(1)?;
            let body: Option<String> = row.get(2)?;
            let flags: Option<i64> = row.get(8)?;
            let sniff = SniffHeaders {
                auto_submitted: row.get(3)?,
                list_id: row.get(4)?,
                list_unsubscribe: row.get(5)?,
                precedence: row.get(6)?,
                content_type: row.get(7)?,
                x_autoreply: flags.is_some_and(|f| f & 1 != 0),
                x_autorespond: flags.is_some_and(|f| f & 2 != 0),
                x_loop: flags.is_some_and(|f| f & 4 != 0),
                return_path_local: row.get(9)?,
                from_local: row.get(10)?,
            };
            let sniff_ref = if sniff.is_absent() {
                None
            } else {
                Some(&sniff)
            };
            let pointer: Option<(String, String)> = probe
                .query_row(params![message_id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match floor_type(sniff_ref, subject.as_deref(), body.as_deref()) {
                Some(category) => {
                    if stampable(&pointer, category) {
                        set_classification_tx(
                            &tx,
                            message_id,
                            ClassificationKind::Type,
                            category,
                            ClassificationSource::Rules,
                            None,
                            None,
                            None,
                            now,
                        )?;
                        written += 1;
                    }
                }
                None => {
                    if pointer
                        .as_ref()
                        .is_some_and(|(_, source)| source == "rules")
                    {
                        delete.execute(params![message_id])?;
                    }
                }
            }
        }
    }
    tx.commit()?;
    Ok(written)
}

/// Stamp one message's floor category atomically. Both ingestion
/// origins call this beside their sniff capture inside their own
/// transaction (a `&Transaction` coerces to the `&Connection` taken
/// here and the statements join it); an autocommit caller gets a
/// dedicated wrap so the probe and the ledger write can never split
/// across a crash. Same precedence law as the sweep; returns true
/// when the pointer was written.
pub(crate) fn stamp_type_floor(
    conn: &Connection,
    message_id: i64,
    category: &str,
    now_unix_ms: u64,
) -> rusqlite::Result<bool> {
    if conn.is_autocommit() {
        let tx = conn.unchecked_transaction()?;
        let written = stamp_type_floor_inner(&tx, message_id, category, now_unix_ms)?;
        tx.commit()?;
        Ok(written)
    } else {
        stamp_type_floor_inner(conn, message_id, category, now_unix_ms)
    }
}

fn stamp_type_floor_inner(
    conn: &Connection,
    message_id: i64,
    category: &str,
    now_unix_ms: u64,
) -> rusqlite::Result<bool> {
    let pointer: Option<(String, String)> = conn
        .query_row(POINTER_PROBE_SQL, params![message_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if !stampable(&pointer, category) {
        return Ok(false);
    }
    set_classification_tx(
        conn,
        message_id,
        ClassificationKind::Type,
        category,
        ClassificationSource::Rules,
        None,
        None,
        None,
        now_unix_ms,
    )?;
    Ok(true)
}

/// Delete a message's rules-source type pointer when no floor rule
/// fires — the ingestion hooks' counterpart of the sweep's heal
/// branch, so a stale rules verdict cannot outlive the pass that
/// just re-derived the message. History stays append-only; user and
/// model pointers are untouched.
pub(crate) fn clear_type_floor(conn: &Connection, message_id: i64) -> rusqlite::Result<usize> {
    conn.execute(POINTER_DELETE_SQL, params![message_id])
}

/// The precedence law for a rules write against the pointer the
/// message holds: user never moves, an identical rules verdict is
/// already current, everything else (model pointers, stale rules
/// pointers, no pointer) takes the write.
fn stampable(pointer: &Option<(String, String)>, category: &str) -> bool {
    match pointer {
        Some((existing, source)) => {
            source != "user" && !(source == "rules" && existing == category)
        }
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ledger::{self, ClassificationKind, ClassificationSource};
    use crate::store::rebuild::{reconcile_derivation_versions, DerivationReconcile};
    use crate::store::schema;
    use crate::store::testutil::scratch;
    use rusqlite::Connection;

    /// The either-text probe: rule 2's subject scan OR rule 6's
    /// body scan.
    fn otp_detected(subject: Option<&str>, body: Option<&str>) -> bool {
        otp_subject_pair(subject) || otp_body_pair(body)
    }

    fn sniff_with(tweak: impl FnOnce(&mut SniffHeaders)) -> SniffHeaders {
        let mut sniff = SniffHeaders::default();
        tweak(&mut sniff);
        sniff
    }

    #[test]
    fn floor_rules_each_fire_alone() {
        let bounce_local = sniff_with(|s| s.return_path_local = Some("mailer-daemon".into()));
        assert_eq!(floor_type(Some(&bounce_local), None, None), Some("bounce"));
        let bounce_from = sniff_with(|s| s.from_local = Some("Postmaster".into()));
        assert_eq!(floor_type(Some(&bounce_from), None, None), Some("bounce"));
        let bounce_report = sniff_with(|s| {
            s.content_type = Some("Multipart/Report; report-type=delivery-status".into())
        });
        assert_eq!(floor_type(Some(&bounce_report), None, None), Some("bounce"));

        let auto = sniff_with(|s| s.auto_submitted = Some("auto-generated".into()));
        assert_eq!(floor_type(Some(&auto), None, None), Some("auto-reply"));
        let auto_x_header = sniff_with(|s| {
            s.auto_submitted = Some("NO".into());
            s.x_autoreply = true;
        });
        assert_eq!(
            floor_type(Some(&auto_x_header), None, None),
            Some("auto-reply")
        );
        // X-Loop is list-loop prevention, not an autoreply marker.
        let x_loop_only = sniff_with(|s| s.x_loop = true);
        assert_eq!(floor_type(Some(&x_loop_only), None, None), None);

        let calendar =
            sniff_with(|s| s.content_type = Some("Text/Calendar; method=REQUEST".into()));
        assert_eq!(floor_type(Some(&calendar), None, None), Some("calendar"));

        assert_eq!(
            floor_type(None, Some("Your login code"), Some("The code is 4182")),
            Some("verification-code")
        );
        assert_eq!(
            floor_type(None, Some("842335 — Ledgerly verification code"), None),
            Some("verification-code"),
            "a subject pair fires with no body at all"
        );

        let list = sniff_with(|s| s.list_id = Some("<news.example.test>".into()));
        assert_eq!(floor_type(Some(&list), None, None), Some("mailing-list"));

        let unsub = sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()));
        assert_eq!(floor_type(Some(&unsub), None, None), Some("newsletter"));
        for precedence in ["Bulk", "JUNK", "list"] {
            let bulk = sniff_with(|s| s.precedence = Some(precedence.into()));
            assert_eq!(
                floor_type(Some(&bulk), None, None),
                Some("newsletter"),
                "precedence {precedence}"
            );
        }
        let first_class = sniff_with(|s| s.precedence = Some("first-class".into()));
        assert_eq!(floor_type(Some(&first_class), None, None), None);

        assert_eq!(
            floor_type(None, Some("Lunch tomorrow?"), Some("See you at noon.")),
            None,
            "residue goes to the model stage"
        );
    }

    #[test]
    fn floor_precedence_first_match_wins() {
        // A DSN from mailer-daemon quoting an OTP subject: bounce
        // wins at 1 — the delivery report is about the code mail,
        // not the code mail itself.
        let dsn = sniff_with(|s| {
            s.return_path_local = Some("mailer-daemon".into());
            s.list_id = Some("<list.example.test>".into());
        });
        assert_eq!(
            floor_type(
                Some(&dsn),
                Some("842335 — Ledgerly verification code"),
                None
            ),
            Some("bounce")
        );

        // A List-Id loses to a subject code pair: position 2 wins
        // over 4 — a subject that IS a code announcement is
        // decisive even on list-bearing mail.
        let list_code = sniff_with(|s| s.list_id = Some("<list.example.test>".into()));
        assert_eq!(
            floor_type(
                Some(&list_code),
                Some("842335 — Ledgerly verification code"),
                None
            ),
            Some("verification-code")
        );

        // A List-Id beats the auto-reply signals: list software
        // sets Auto-Submitted on every post — the mailing-list rule
        // at 4 is the truth for list mail (and rule 7's List-Id
        // gate would catch it anyway).
        let auto_list = sniff_with(|s| {
            s.auto_submitted = Some("auto-generated".into());
            s.list_id = Some("<list.example.test>".into());
        });
        assert_eq!(
            floor_type(Some(&auto_list), None, None),
            Some("mailing-list")
        );

        let loop_list = sniff_with(|s| {
            s.x_loop = true;
            s.list_id = Some("<list.example.test>".into());
        });
        assert_eq!(
            floor_type(Some(&loop_list), None, None),
            Some("mailing-list")
        );

        // X-Autoreply alone, no List-Id: the classic autoreply —
        // rule 7 fires with nothing before it.
        let autoreply_alone = sniff_with(|s| {
            s.auto_submitted = Some("NO".into());
            s.x_autoreply = true;
        });
        assert_eq!(
            floor_type(Some(&autoreply_alone), None, None),
            Some("auto-reply")
        );

        // The ESP 2FA shape: a List-Unsubscribe header on
        // transactional mail loses to a subject code pair —
        // position 2 beats 5.
        let unsub = sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()));
        assert_eq!(
            floor_type(
                Some(&unsub),
                Some("842335 — Ledgerly verification code"),
                None
            ),
            Some("verification-code")
        );

        // The promo shape: code-shaped body text ("code expires" +
        // SAVE20) under bulk headers stays a newsletter — position
        // 5 beats a body-only pair at 6.
        let promo = sniff_with(|s| {
            s.list_unsubscribe = Some("<https://u.example.test>".into());
            s.precedence = Some("bulk".into());
        });
        assert_eq!(
            floor_type(
                Some(&promo),
                Some("This week's best deals"),
                Some("Your code expires soon! Use SAVE20")
            ),
            Some("newsletter")
        );

        // Auto-Submitted with no list headers and only a body pair —
        // position 6 beats 7, so OTP mail still types
        // verification-code.
        let auto_body = sniff_with(|s| s.auto_submitted = Some("auto-generated".into()));
        assert_eq!(
            floor_type(
                Some(&auto_body),
                Some("Your verification code"),
                Some("This code expires in 10 minutes.\n\n4182")
            ),
            Some("verification-code")
        );

        // Auto-Submitted alone, no pair anywhere: the residual
        // machine-header type.
        let auto_alone = sniff_with(|s| s.auto_submitted = Some("auto-generated".into()));
        assert_eq!(
            floor_type(Some(&auto_alone), None, None),
            Some("auto-reply")
        );

        // Cross-text split fires nothing: the keyword lives in the
        // subject, the number in the body, and no header rule
        // applies.
        assert_eq!(
            floor_type(
                None,
                Some("The code is on the fridge"),
                Some("…house number 4711…")
            ),
            None
        );

        // Nothing matches: None.
        let quiet = sniff_with(|s| s.precedence = Some("first-class".into()));
        assert_eq!(
            floor_type(Some(&quiet), Some("Hello"), Some("Plain words")),
            None
        );
    }

    /// The shapes the eval's planted OTP emails and exemplars use.
    #[test]
    fn otp_corpus_shapes_fire() {
        assert!(otp_detected(
            Some("842335 — Ledgerly verification code"),
            None
        ));
        assert!(otp_detected(
            Some("Your Northbeam verification code is 255913"),
            None
        ));
        assert!(otp_detected(
            Some("418 702 is your Cipherholm code"),
            Some("Your Cipherholm verification code is:\n\n418 702\n"),
        ));
        assert!(otp_detected(
            Some("Your verification code"),
            Some(
                "Use this code to complete your Ledgerly sign-in.\n\nETJ7NKSX\n\nThis code expires in 10 minutes."
            ),
        ));
        // The code-in-subject bank shape: no keyword phrase in the
        // subject — the expiry footer proves it.
        assert!(otp_detected(
            Some("Banque Rouvigny: 804352 is your code"),
            Some(
                "Use this code to complete your Banque Rouvigny sign-in.\n\n804352\n\nThis code expires in 10 minutes."
            ),
        ));
        // Word-bounded "otp" carries the security-product shape.
        assert!(otp_detected(
            Some("Your security code"),
            Some(
                "Use this code to verify your Boltwright sign-in.\n\n293-741\n\nThis OTP is valid for 15 minutes from the receipt of this email."
            ),
        ));
    }

    /// The eval generator's own OTP phrasing ("the code is {code}")
    /// and the prose shapes that must stay out of the floor.
    #[test]
    fn otp_code_is_phrase_fires_bounded() {
        assert!(otp_detected(None, Some("Your code is 493721")));
        assert!(!otp_detected(
            Some("Spec notes"),
            Some("encode is a step in the pipeline; see page 4182")
        ));
        assert!(!otp_detected(Some("review your code, ticket 4182"), None));
    }

    /// The owner's French-heavy mailbox: accented keywords fire in
    /// their lowercase and uppercase real-world forms, and the German
    /// compounds fire too.
    #[test]
    fn otp_french_german_keywords_fire() {
        assert!(otp_detected(
            Some("Votre code de vérification : 582 914"),
            None
        ));
        assert!(otp_detected(
            Some("VOTRE CODE DE VÉRIFICATION : 582 914"),
            None
        ));
        assert!(otp_detected(Some("Bestätigungscode: 4471"), None));
        assert!(otp_detected(
            None,
            Some("Votre code expire dans 10 minutes.\n\n582914")
        ));
    }

    /// The possessive French and German code leads and bare "pin" —
    /// delimited, so "pinning" and "opinion" carry no keyword. The
    /// weak leads and "pin" live in the body scan only.
    #[test]
    fn otp_votre_ihr_pin_fire_bounded() {
        assert!(otp_detected(None, Some("Votre code : 582 914")));
        assert!(otp_detected(None, Some("Ihr Code: 4471")));
        assert!(
            otp_detected(None, Some("Your PIN is 9931")),
            "the body scan keeps pin"
        );
        assert!(
            !otp_detected(Some("Your PIN is 9931"), None),
            "pin left the subject scan"
        );
        assert!(!otp_detected(Some("pinning hopes on 2026"), None));
        assert!(!otp_detected(Some("opinion poll 4471"), None));
    }

    /// The weak possessive leads demand sentence-level
    /// co-occurrence with the token: the splitter breaks on `.?!;`
    /// and newlines and trims.
    #[test]
    fn otp_weak_leads_need_same_sentence() {
        assert!(!otp_detected(
            None,
            Some("Votre code postal vous sera envoyé. Le dossier porte le numéro 4471.")
        ));
        assert!(otp_detected(None, Some("Votre code : 582 914")));
        assert!(otp_detected(
            None,
            Some("Votre code de vérification est 582 914")
        ));
        assert!(otp_detected(None, Some("Ihr Code: 4471")));
        assert!(!otp_detected(
            None,
            Some("wir prüfen ihr code. Ref 9931 im Anhang.")
        ));
        assert!(!otp_detected(
            None,
            Some("the code is simple. see ref 4471")
        ));
        assert!(otp_detected(None, Some("the code is 493721")));
        assert!(!otp_detected(None, Some("Votre code\n582 914")));
    }

    /// The weak-pair splitter's edges: a colon-ended label joins
    /// the sentence after it (the French HTML-OTP shape puts the
    /// code on its own line), a decimal's dot is not a sentence
    /// end, and the other breaks still split.
    #[test]
    fn otp_weak_pair_splitter_edges() {
        assert!(otp_detected(None, Some("Votre code :\n582 914")));
        assert!(otp_detected(None, Some("Votre code : \n582 914")));
        assert!(!otp_detected(None, Some("Voici votre code. Tapez 4471.")));
        assert!(!otp_detected(None, Some("votre code; ref 4471")));
        assert!(otp_detected(
            None,
            Some("votre code 3.50 rembourse — clé 4471")
        ));
        assert!(!otp_detected(None, Some("Votre code\n582 914")));
        assert!(otp_detected(
            None,
            Some("Votre code d'accès :\nÉtape 2 — votre clé :\n582 914")
        ));
    }

    /// The subject strong set is the body strong set minus exactly
    /// "pin" — a keyword added to the body set must not silently
    /// drift the subject set.
    #[test]
    fn strong_subject_set_is_the_body_set_minus_pin() {
        let body_only: Vec<&str> = STRONG_KEYWORDS
            .iter()
            .copied()
            .filter(|k| !STRONG_SUBJECT_KEYWORDS.contains(k))
            .collect();
        assert_eq!(body_only, vec!["pin"]);
        assert!(STRONG_SUBJECT_KEYWORDS.len() == STRONG_KEYWORDS.len() - 1);
    }

    /// "pin" is body-scan only: a promo subject ("PIN your style —
    /// SAVE20" under List-Unsubscribe) types newsletter instead of
    /// verification-code — the exact class the strong-only subject
    /// narrowing excludes.
    #[test]
    fn pin_leaves_the_subject_scan() {
        let unsub = sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()));
        assert_eq!(
            floor_type(Some(&unsub), Some("PIN your style — SAVE20"), None),
            Some("newsletter")
        );
        assert_eq!(
            floor_type(None, None, Some("Your PIN is 9931")),
            Some("verification-code"),
            "the body pair still fires a PIN code with no headers at all"
        );
    }

    /// The newsletter rule skips code-announcement subjects: an ESP
    /// 2FA mail under List-Unsubscribe whose subject carries a
    /// strong phrase (token in the body) falls through rule 5 to
    /// the body pair at rule 6 instead of typing newsletter
    /// stickily; a plain promo keeps its newsletter verdict.
    #[test]
    fn newsletter_rule_skips_code_announcement_subjects() {
        let unsub = sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()));
        assert_eq!(
            floor_type(
                Some(&unsub),
                Some("Your verification code"),
                Some("Your verification code is 4182")
            ),
            Some("verification-code")
        );
        assert_eq!(
            floor_type(
                Some(&unsub),
                Some("This week's best deals"),
                Some("Member prices inside")
            ),
            Some("newsletter")
        );
    }

    /// The subject scan takes only the strong announcement phrases:
    /// a soft-only promo subject falls through to the list rules
    /// even when the body carries a pair, and a strong subject
    /// still outranks an unsubscribe header (the ESP 2FA shape).
    #[test]
    fn subject_scan_is_strong_only() {
        let unsub = sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()));
        assert_eq!(
            floor_type(
                Some(&unsub),
                Some("Votre code SAVE20 expire bientôt"),
                Some("Votre code : 582 914")
            ),
            Some("newsletter")
        );
        assert_eq!(
            floor_type(Some(&unsub), Some("Your verification code is 255913"), None),
            Some("verification-code")
        );
        // A weak-only pair in the subject types nothing on its own.
        assert_eq!(floor_type(None, Some("Votre code : 582 914"), None), None);
    }

    #[test]
    fn otp_negatives_do_not_fire() {
        // Promo code: a token is present but no keyword.
        assert!(!otp_detected(
            Some("Summer sale"),
            Some("Use code SUMMER20 for 20% off")
        ));
        // Keyword with no token anywhere.
        assert!(!otp_detected(
            Some("Your verification code"),
            Some("We sent you a message about your account security.")
        ));
        // A lone uppercase dictionary word carries no digit.
        assert!(!otp_detected(
            Some("Your verification code"),
            Some("The magic word today is SCAM.")
        ));
        // Postal-code-like runs embedded in longer alphanumerics.
        assert!(!otp_detected(
            Some("Your verification code"),
            Some("Parcel at Packstation addr74210 is ready.")
        ));
        // "otp" is word-bounded: "hotpot" carries no keyword.
        assert!(!otp_detected(
            Some("Dinner plans"),
            Some("hotpot recipe, serves 4182 people")
        ));
        // Phrases are delimited: "code is" inside "encode is" hits
        // nothing.
        assert!(!otp_detected(
            Some("Spec notes"),
            Some("how we encode is documented; see page 4182")
        ));
        // A bare 19xx/20xx four-digit run is a year, not a code.
        assert!(!otp_detected(
            Some("Your verification code"),
            Some("Membership renewed for 2024")
        ));
        // Same-text locality: the keyword in the subject plus the
        // token in the body is the household shape, not OTP.
        assert!(!otp_detected(
            Some("The code is on the fridge"),
            Some("…house number 4711…")
        ));
    }

    #[test]
    fn code_token_shapes() {
        assert!(token_in_text("842335"));
        assert!(token_in_text("your code is 4182 today"));
        assert!(token_in_text("ETJ7NKSX"));
        assert!(token_in_text("418 702"));
        assert!(token_in_text("418-702"));
        assert!(token_in_text("ref 255913."));
        // Never inside a longer alphanumeric run.
        assert!(!token_in_text("x842335y"));
        assert!(!token_in_text("ref842335"));
        assert!(!token_in_text("842335b"));
        // Too short, too long, or digit-free.
        assert!(!token_in_text("842"));
        assert!(!token_in_text("8423358423"));
        assert!(!token_in_text("ABCDEFGH"));
        // The split shape joins exactly two three-digit runs with one
        // space or hyphen.
        assert!(!token_in_text("418  702"));
        assert!(!token_in_text("418 x 702"));
        assert!(!token_in_text("41 8 702"));
        assert!(!token_in_text("418.702"));
        // Non-ASCII boundaries are still boundaries.
        assert!(token_in_text("code 842335—now"));
        // A bare 19xx/20xx four-digit run is a year, not a code.
        assert!(!token_in_text("renewed for 2024"));
        assert!(!token_in_text("the year 1999"));
        assert!(token_in_text("ref 12024"));
    }

    fn open_store(tag: &str) -> (Connection, std::path::PathBuf) {
        let dir = scratch(tag);
        let conn = schema::open(&dir.join("anymatter.db")).unwrap();
        conn.execute(
            "INSERT INTO mailboxes (mail_rowid, url, account_uuid, path, kind)
             VALUES (1, 'imap://t/INBOX', 'acct', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();
        (conn, dir)
    }

    fn insert_message(
        conn: &Connection,
        message_id: i64,
        subject: Option<&str>,
        body: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO messages
                (mail_rowid, mailbox_id, message_id, subject, body_text, body_state, body_version)
             VALUES (?1, 1, ?2, ?3, ?4, 'ready', 1)",
            params![message_id, message_id, subject, body],
        )
        .unwrap();
    }

    fn type_pointer(conn: &Connection, message_id: i64) -> Option<(String, String)> {
        conn.query_row(
            "SELECT category, source FROM classification_current
              WHERE message_id = ?1 AND kind = 'type'",
            [message_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap()
    }

    fn history_len(conn: &Connection, message_id: i64) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM classifications WHERE message_id = ?1 AND kind = 'type'",
            [message_id],
            |r| r.get(0),
        )
        .unwrap()
    }

    fn meta(conn: &Connection, key: &str) -> Option<String> {
        conn.query_row("SELECT v FROM meta WHERE k = ?1", [key], |r| r.get(0))
            .optional()
            .unwrap()
    }

    /// The full sweep law: stamps what the rules prove, leaves user
    /// pointers untouched, displaces model pointers, deletes a rules
    /// pointer whose rule stopped firing (history stays), and is a
    /// no-op the second time through.
    #[test]
    fn sweep_stamps_skips_displaces_and_heals() {
        let (conn, dir) = open_store("sweep");
        insert_message(&conn, 1001, Some("Weekly digest"), Some("Digest words."));
        sniff_with(|s| s.list_id = Some("<news.example.test>".into()))
            .write_once(&conn, 1001)
            .unwrap();
        insert_message(
            &conn,
            1002,
            Some("Your verification code"),
            Some("ETJ7NKSX\n\nThis code expires in 10 minutes."),
        );
        insert_message(&conn, 1003, Some("Lunch"), Some("See you at noon."));

        insert_message(&conn, 1004, Some("Digest two"), Some("words"));
        sniff_with(|s| s.list_id = Some("<news.example.test>".into()))
            .write_once(&conn, 1004)
            .unwrap();
        ledger::set_classification(
            &conn,
            1004,
            ClassificationKind::Type,
            "personal",
            ClassificationSource::User,
            None,
            None,
            None,
            1_000,
        )
        .unwrap();

        insert_message(&conn, 1005, Some("Digest three"), Some("words"));
        sniff_with(|s| s.list_unsubscribe = Some("<https://u.example.test>".into()))
            .write_once(&conn, 1005)
            .unwrap();
        ledger::set_classification(
            &conn,
            1005,
            ClassificationKind::Type,
            "receipt",
            ClassificationSource::Model,
            Some("gemma"),
            None,
            None,
            1_000,
        )
        .unwrap();

        let written = sweep_typefloor(&conn).unwrap();
        assert_eq!(written, 3, "1001, 1002 stamped; 1005 displaced");
        assert_eq!(
            type_pointer(&conn, 1001),
            Some(("mailing-list".into(), "rules".into()))
        );
        assert_eq!(
            type_pointer(&conn, 1002),
            Some(("verification-code".into(), "rules".into()))
        );
        assert_eq!(type_pointer(&conn, 1003), None);
        assert_eq!(
            type_pointer(&conn, 1004),
            Some(("personal".into(), "user".into())),
            "user pointer survives unchanged"
        );
        assert_eq!(
            history_len(&conn, 1004),
            1,
            "no rules history for a user pointer"
        );
        assert_eq!(
            type_pointer(&conn, 1005),
            Some(("newsletter".into(), "rules".into())),
            "rules displace the model pointer"
        );
        assert_eq!(history_len(&conn, 1005), 2, "model history row stays");

        // Idempotent: every rules pointer is already current.
        assert_eq!(sweep_typefloor(&conn).unwrap(), 0);

        // A rule that stops firing after a data change loses its
        // pointer; history stays append-only.
        conn.execute(
            "DELETE FROM message_sniff_headers WHERE message_id = 1001",
            [],
        )
        .unwrap();
        assert_eq!(
            sweep_typefloor(&conn).unwrap(),
            0,
            "a delete is not a write"
        );
        assert_eq!(type_pointer(&conn, 1001), None);
        assert_eq!(history_len(&conn, 1001), 1);

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The stamp law through the open-time funnel: missing on a
    /// data-bearing store at version 1 seeds and sweeps, "0" wipes
    /// the rules pointers and re-sweeps, a newer stamp keeps and
    /// sweeps nothing.
    #[test]
    fn typefloor_stamp_reconcile_seeds_wipes_and_keeps() {
        let (conn, dir) = open_store("typefloor-stamp");
        insert_message(
            &conn,
            1001,
            Some("Your verification code"),
            Some("This code expires in 10 minutes.\n\n4182"),
        );

        assert_eq!(
            reconcile_derivation_versions(&conn, 1_000).unwrap(),
            DerivationReconcile::Current
        );
        assert_eq!(meta(&conn, "derivation.typefloor").as_deref(), Some("1"));
        assert_eq!(
            type_pointer(&conn, 1001),
            Some(("verification-code".into(), "rules".into()))
        );
        assert_eq!(history_len(&conn, 1001), 1);

        conn.execute(
            "UPDATE meta SET v = '0' WHERE k = 'derivation.typefloor'",
            [],
        )
        .unwrap();
        assert_eq!(
            reconcile_derivation_versions(&conn, 2_000).unwrap(),
            DerivationReconcile::Current
        );
        assert_eq!(meta(&conn, "derivation.typefloor").as_deref(), Some("1"));
        assert_eq!(
            type_pointer(&conn, 1001),
            Some(("verification-code".into(), "rules".into()))
        );
        assert_eq!(
            history_len(&conn, 1001),
            2,
            "the wipe dropped the pointer and the re-sweep re-stamped it"
        );

        conn.execute(
            "UPDATE meta SET v = '99' WHERE k = 'derivation.typefloor'",
            [],
        )
        .unwrap();
        conn.execute(
            "DELETE FROM classification_current WHERE message_id = 1001 AND kind = 'type'",
            [],
        )
        .unwrap();
        assert_eq!(
            reconcile_derivation_versions(&conn, 3_000).unwrap(),
            DerivationReconcile::Current
        );
        assert_eq!(meta(&conn, "derivation.typefloor").as_deref(), Some("99"));
        assert_eq!(
            type_pointer(&conn, 1001),
            None,
            "a newer stamp sweeps nothing"
        );

        drop(conn);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
