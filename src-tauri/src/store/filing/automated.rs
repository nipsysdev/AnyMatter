//! Human-vs-automated header sniff: a pure scheduling hint for the
//! filing pipeline's lane ordering (human conversations before
//! automated ones). Seven ordered rules, first match wins; a missing
//! header is absent and its rule falls through. The verdict is never
//! persisted and never a classification record — the classification
//! layer owns that decision independently of this hint.
//!
//! Store side of the same stage: [`SniffHeaders`] is the capture
//! shape both ingestion origins write once into
//! `message_sniff_headers` (v20) — mbox import at parse, the Apple
//! mirror during the `.emlx` body pass — and [`load`] reads it back
//! for the scheduler. Values are store-only (PII class of
//! `messages.sender`), never logs.

use rusqlite::{params, Connection, OptionalExtension};

/// Header inputs for one message's human/automated sniff.
///
/// Field values are raw header values (or address localparts); header
/// lookup is the caller's job, case-insensitive by nature. Value
/// comparison here is case-insensitive, and an empty or
/// whitespace-only value counts as absent. `None`/`false` means the
/// header is not available — every rule keyed on it falls through.
///
/// Per-origin availability (message_sniff_headers capture):
///
/// * mbox-imported rows: `import/parse.rs` scans the full RFC 5322
///   bytes at parse and writes every field once at row construction.
/// * Mirrored Apple Mail rows: the body pass reads each `.emlx` and
///   captures the same fields alongside the body advance; a row whose
///   file was never readable (missing, oversized, unparseable) has no
///   sniff row at all.
/// * Rows with no sniff row (fileless mirrors, pre-v20 stores,
///   capture failures) fall back to the `messages.sender` localpart
///   at [`load`] time — rules 1-5 and the Return-Path arm stay dark
///   for them. That recall gap is accepted: a missed automated mail
///   merely gets human scheduling priority.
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

/// The sniff inputs for one message as owned strings — the shape both
/// ingestion origins capture from raw RFC 5322 bytes
/// ([`SniffHeaders::from_raw_message`]) and [`load`] hands back from
/// the store. Header presence follows the sniff's own law: a value
/// that is empty or whitespace-only after trim is absent (`None`).
/// Localparts are lowercased at capture. Values live in the store
/// only — same PII class as `messages.sender` — and never enter
/// logs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SniffHeaders {
    pub auto_submitted: Option<String>,
    pub list_id: Option<String>,
    pub list_unsubscribe: Option<String>,
    pub precedence: Option<String>,
    /// Verbatim `Content-Type` value (parameters included); the
    /// multipart/report boundary check happens at sniff time.
    pub content_type: Option<String>,
    pub x_autoreply: bool,
    pub x_autorespond: bool,
    pub x_loop: bool,
    pub return_path_local: Option<String>,
    pub from_local: Option<String>,
}

impl SniffHeaders {
    /// Scan the top header block of raw RFC 5322 message bytes (the
    /// same shape `import` gets from mboxrd and the body pass gets
    /// from `.emlx` framing). One pass over the header block, no MIME
    /// parse; continuation lines fold into the value with a single
    /// space; the first non-empty occurrence of a header wins; a
    /// malformed line (no colon) ends the block; the body is never
    /// touched. Non-UTF-8 input yields an all-absent capture.
    pub fn from_raw_message(raw: &[u8]) -> Self {
        let mut out = Self::default();
        let text = std::str::from_utf8(raw).unwrap_or("");
        let mut lines = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        let mut pending = lines.next();
        while let Some(line) = pending.take().or_else(|| lines.next()) {
            if line.is_empty() {
                break; // blank line ends the header block
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                continue; // orphan continuation before any header
            }
            let Some((name, value)) = line.split_once(':') else {
                break; // malformed line ends the block
            };
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let mut value = value.trim().to_string();
            for next in lines.by_ref() {
                if next.starts_with(' ') || next.starts_with('\t') {
                    let folded = next.trim();
                    if !folded.is_empty() {
                        if !value.is_empty() {
                            value.push(' ');
                        }
                        value.push_str(folded);
                    }
                } else {
                    pending = Some(next);
                    break;
                }
            }
            match name.as_str() {
                "auto-submitted" => set_first(&mut out.auto_submitted, value),
                "list-id" => set_first(&mut out.list_id, value),
                "list-unsubscribe" => set_first(&mut out.list_unsubscribe, value),
                "precedence" => set_first(&mut out.precedence, value),
                "content-type" => set_first(&mut out.content_type, value),
                "x-autoreply" => out.x_autoreply |= present(&value),
                "x-autorespond" => out.x_autorespond |= present(&value),
                "x-loop" => out.x_loop |= present(&value),
                "return-path" => set_first_localpart(&mut out.return_path_local, &value),
                "from" => set_first_localpart(&mut out.from_local, &value),
                _ => {}
            }
        }
        out
    }

    /// Borrow view for the sniff itself: [`is_automated`] consumes
    /// this.
    pub fn headers(&self) -> MailHeaders<'_> {
        MailHeaders {
            auto_submitted: self.auto_submitted.as_deref(),
            list_id: self.list_id.as_deref(),
            list_unsubscribe: self.list_unsubscribe.as_deref(),
            precedence: self.precedence.as_deref(),
            content_type: self.content_type.as_deref(),
            x_autoreply: self.x_autoreply,
            x_autorespond: self.x_autorespond,
            x_loop: self.x_loop,
            return_path_local: self.return_path_local.as_deref(),
            from_local: self.from_local.as_deref(),
        }
    }

    /// True when no field is populated — nothing worth writing, and a
    /// written all-absent row would lock out the sender fallback.
    pub fn is_absent(&self) -> bool {
        self.auto_submitted.is_none()
            && self.list_id.is_none()
            && self.list_unsubscribe.is_none()
            && self.precedence.is_none()
            && self.content_type.is_none()
            && !self.x_autoreply
            && !self.x_autorespond
            && !self.x_loop
            && self.return_path_local.is_none()
            && self.from_local.is_none()
    }

    /// Write-once insert into `message_sniff_headers`: an existing
    /// row is left untouched (`INSERT OR IGNORE`) — capture happens
    /// at ingestion and is never updated, so a later re-derivation of
    /// the same message cannot rewrite history.
    pub fn write_once(&self, conn: &Connection, message_id: i64) -> rusqlite::Result<usize> {
        let flags = x_auto_flags(self.x_autoreply, self.x_autorespond, self.x_loop);
        conn.execute(
            "INSERT OR IGNORE INTO message_sniff_headers
                (message_id, auto_submitted, list_id, list_unsubscribe, precedence,
                 content_type, x_auto_flags, return_path_local, from_local)
              VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                message_id,
                self.auto_submitted,
                self.list_id,
                self.list_unsubscribe,
                self.precedence,
                self.content_type,
                flags,
                self.return_path_local,
                self.from_local
            ],
        )
    }
}

/// Load the sniff inputs for one message (stable `messages.message_id`,
/// never `mail_rowid`). Prefers the `message_sniff_headers` row; when
/// no row exists (pre-v20 stores, fileless mirrors, capture
/// failures), falls back to the From localpart of `messages.sender`.
/// A store error degrades to all-absent — a scheduling hint never
/// fails a caller.
pub fn load(conn: &Connection, message_id: i64) -> SniffHeaders {
    let row = conn
        .query_row(
            "SELECT auto_submitted, list_id, list_unsubscribe, precedence, content_type,
                    x_auto_flags, return_path_local, from_local
              FROM message_sniff_headers WHERE message_id = ?1",
            [message_id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            },
        )
        .optional();
    match row {
        Ok(Some((
            auto_submitted,
            list_id,
            list_unsubscribe,
            precedence,
            content_type,
            flags,
            return_path_local,
            from_local,
        ))) => SniffHeaders {
            auto_submitted,
            list_id,
            list_unsubscribe,
            precedence,
            content_type,
            x_autoreply: flags.is_some_and(|f| f & 1 != 0),
            x_autorespond: flags.is_some_and(|f| f & 2 != 0),
            x_loop: flags.is_some_and(|f| f & 4 != 0),
            return_path_local,
            from_local,
        },
        _ => sender_fallback(conn, message_id),
    }
}

/// The pre-v20 world: only `messages.sender` (a bare address) is
/// derivable, and only its localpart feeds the sniff.
fn sender_fallback(conn: &Connection, message_id: i64) -> SniffHeaders {
    let sender = conn
        .query_row(
            "SELECT sender FROM messages WHERE message_id = ?1",
            [message_id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional();
    let from_local = sender
        .ok()
        .flatten()
        .flatten()
        .and_then(|sender| localpart(&sender));
    SniffHeaders {
        from_local,
        ..SniffHeaders::default()
    }
}

fn set_first(slot: &mut Option<String>, value: String) {
    if slot.is_none() && present(&value) {
        *slot = Some(value);
    }
}

/// First-parsed-wins localpart: an angle-less second From cannot
/// displace a localpart already captured from the first.
fn set_first_localpart(slot: &mut Option<String>, value: &str) {
    if slot.is_none() {
        *slot = localpart(value);
    }
}

fn present(value: &str) -> bool {
    !value.trim().is_empty()
}

/// Localpart of the first address in a header value, lowercased:
/// angle-bracket form (`Name <local@dom>`, `Return-Path: <local@dom>`)
/// first, else the first bare token before the `@`. No `@`, no
/// localpart — the field stays absent.
fn localpart(value: &str) -> Option<String> {
    let first = value.split(',').next().unwrap_or(value);
    let addr = if let Some(open) = first.find('<') {
        let rest = &first[open + 1..];
        let close = rest.find('>')?;
        &rest[..close]
    } else {
        first
    };
    let at = addr.rfind('@')?;
    let local = addr[..at].trim();
    if local.is_empty() {
        None
    } else {
        Some(local.to_ascii_lowercase())
    }
}

fn x_auto_flags(autoreply: bool, autorespond: bool, is_loop: bool) -> i64 {
    autoreply as i64 | (autorespond as i64) << 1 | (is_loop as i64) << 2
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

    const SNIFF_MESSAGE: &str = "Return-Path: <MAILER-DAEMON@example.test>\n\
         From: Mail Delivery Subsystem <Mailer-Daemon@Example.Test>\n\
         Auto-Submitted: auto-replied (notice)\n\
         List-Id: <acme.announce.example.test>\n\
         List-Unsubscribe: <https://news.example.test/unsub?u=1>\n\
         Precedence: Bulk\n\
         Content-Type: multipart/report; report-type=delivery-status;\n\
         \tboundary=\"b1\"\n\
         X-Autorespond: vacation\n\
         \n\
         Body prose that must never be scanned: Auto-Submitted: no\n";

    #[test]
    fn scanner_captures_every_sniff_field() {
        let sniff = SniffHeaders::from_raw_message(SNIFF_MESSAGE.as_bytes());
        assert_eq!(
            sniff.auto_submitted.as_deref(),
            Some("auto-replied (notice)")
        );
        assert_eq!(
            sniff.list_id.as_deref(),
            Some("<acme.announce.example.test>")
        );
        assert_eq!(
            sniff.list_unsubscribe.as_deref(),
            Some("<https://news.example.test/unsub?u=1>")
        );
        assert_eq!(sniff.precedence.as_deref(), Some("Bulk"));
        assert_eq!(
            sniff.content_type.as_deref(),
            Some("multipart/report; report-type=delivery-status; boundary=\"b1\"")
        );
        assert!(sniff.x_autorespond);
        assert!(!sniff.x_autoreply);
        assert!(!sniff.x_loop);
        assert_eq!(sniff.return_path_local.as_deref(), Some("mailer-daemon"));
        assert_eq!(sniff.from_local.as_deref(), Some("mailer-daemon"));
    }

    /// The full capture path: scan → write-once → load → sniff. The
    /// loaded view must reproduce the machine verdict.
    #[test]
    fn captured_row_round_trips_into_the_sniff() {
        let (store, dir) = crate::store::testutil::crafted("sniff-roundtrip");
        let sniff = SniffHeaders::from_raw_message(SNIFF_MESSAGE.as_bytes());
        store
            .with_conn(|conn| sniff.write_once(conn, 901))
            .unwrap()
            .unwrap();
        let loaded = store.with_conn(|conn| load(conn, 901)).unwrap();
        assert_eq!(loaded, sniff);
        assert!(is_automated(&loaded.headers()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn scanner_stops_at_blank_line_and_folds_continuations() {
        let raw = b"Auto-Submitted: auto-\n  generated\nList-Id: <x.example.test>\n\nAuto-Submitted: no\nFrom: x@y.test\n";
        let sniff = SniffHeaders::from_raw_message(raw);
        assert_eq!(sniff.auto_submitted.as_deref(), Some("auto- generated"));
        assert_eq!(sniff.list_id.as_deref(), Some("<x.example.test>"));
        assert_eq!(sniff.from_local, None, "body headers are not scanned");
    }

    #[test]
    fn scanner_treats_empty_and_malformed_as_absent() {
        let sniff = SniffHeaders::from_raw_message(
            b"Auto-Submitted:   \nPrecedence:\nFrom: real@x.test\nmalformed no colon\n",
        );
        assert_eq!(
            sniff.auto_submitted, None,
            "whitespace-only value is absent"
        );
        assert_eq!(sniff.precedence, None, "empty value is absent");
        assert_eq!(sniff.from_local.as_deref(), Some("real"));
        // A malformed line ends the header block (mail-parser's own
        // behavior) — later body prose is never scanned as headers.
        let sniff =
            SniffHeaders::from_raw_message(b"From: a@x.test\nno colon here\nList-Id: <x.test>\n\n");
        assert_eq!(sniff.from_local.as_deref(), Some("a"));
        assert_eq!(sniff.list_id, None);
    }

    #[test]
    fn scanner_localpart_shapes() {
        let sniff = |from: &str| {
            SniffHeaders::from_raw_message(format!("From: {from}\n\nbody\n").as_bytes())
        };
        assert_eq!(
            sniff("Ann One <ANN@Example.Test>").from_local,
            Some("ann".into())
        );
        assert_eq!(sniff("bare@x.test").from_local, Some("bare".into()));
        assert_eq!(
            sniff("A <a@x.test>, B <b@y.test>").from_local,
            Some("a".into())
        );
        assert_eq!(sniff("Name (Ann) <a@x.test>").from_local, Some("a".into()));
        assert_eq!(sniff("no at sign").from_local, None);
        assert_eq!(sniff("Name <novail>").from_local, None);
        assert_eq!(sniff("").from_local, None);
        assert_eq!(sniff("CRLF Form <c@x.test>").from_local, Some("c".into()));
    }

    #[test]
    fn crlf_headers_scan() {
        let raw = b"From: a@x.test\r\nList-Id: <crlf.example.test>\r\n\r\nbody\r\n";
        let sniff = SniffHeaders::from_raw_message(raw);
        assert_eq!(sniff.from_local.as_deref(), Some("a"));
        assert_eq!(sniff.list_id.as_deref(), Some("<crlf.example.test>"));
    }

    #[test]
    fn non_utf8_input_is_all_absent() {
        let sniff = SniffHeaders::from_raw_message(b"\xff\xfe garbage");
        assert!(sniff.is_absent());
    }

    /// The loader prefers the sniff row over the sender column — even
    /// when they disagree.
    #[test]
    fn load_prefers_the_table_row() {
        let (store, dir) = crate::store::testutil::crafted("sniff-prefers-row");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender)
                      VALUES (10, 1, 501, 'human@example.test')",
                    [],
                )
            })
            .unwrap()
            .unwrap();
        let capture = SniffHeaders {
            list_unsubscribe: Some("<https://u.example.test>".into()),
            from_local: Some("machine".into()),
            ..SniffHeaders::default()
        };
        store
            .with_conn(|conn| capture.write_once(conn, 501))
            .unwrap()
            .unwrap();

        let loaded = store.with_conn(|conn| load(conn, 501)).unwrap();
        assert_eq!(loaded.list_unsubscribe, capture.list_unsubscribe);
        assert_eq!(loaded.from_local.as_deref(), Some("machine"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// No sniff row → the pre-v20 world: only the sender localpart is
    /// derivable, lowercased.
    #[test]
    fn load_falls_back_to_sender_localpart() {
        let (store, dir) = crate::store::testutil::crafted("sniff-fallback");
        store
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages (mail_rowid, mailbox_id, message_id, sender)
                      VALUES (10, 1, 502, 'No-Reply@Example.Test'),
                             (11, 1, 503, 'bare-no-at')",
                    [],
                )
            })
            .unwrap()
            .unwrap();

        let loaded = store.with_conn(|conn| load(conn, 502)).unwrap();
        assert_eq!(loaded.from_local.as_deref(), Some("no-reply"));
        assert!(is_automated(&loaded.headers()));
        let no_at = store.with_conn(|conn| load(conn, 503)).unwrap();
        assert_eq!(no_at.from_local, None);
        let missing = store.with_conn(|conn| load(conn, 999)).unwrap();
        assert!(missing.is_absent());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Write-once: a second capture for the same message leaves the
    /// original row untouched.
    #[test]
    fn write_once_never_updates() {
        let (store, dir) = crate::store::testutil::crafted("sniff-write-once");
        let first = SniffHeaders {
            precedence: Some("bulk".into()),
            ..SniffHeaders::default()
        };
        let second = SniffHeaders {
            precedence: Some("first-class".into()),
            from_local: Some("other".into()),
            ..SniffHeaders::default()
        };
        store
            .with_conn(|conn| {
                first.write_once(conn, 601)?;
                second.write_once(conn, 601)
            })
            .unwrap()
            .unwrap();

        let loaded = store.with_conn(|conn| load(conn, 601)).unwrap();
        assert_eq!(loaded, first);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An all-absent capture must not be written: the row would lock
    /// out the sender fallback while carrying no signal.
    #[test]
    fn absent_capture_reports_absent() {
        assert!(SniffHeaders::default().is_absent());
        assert!(!SniffHeaders::from_raw_message(SNIFF_MESSAGE.as_bytes()).is_absent());
    }
}
