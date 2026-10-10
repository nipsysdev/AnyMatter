//! The typed answer-form contract: the pure data shapes behind a
//! rendered ask answer — outcome, language, the router tool that
//! ran, typed rows, counts, and the direct-answer text slot. Data
//! only: construction and rendering live with the ask flow.

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// How an ask ended. `Answered`: the tool ran and produced rows,
/// counts, or plain text. `NoTool`: no tool exists for the question
/// type yet. `NoMatch`: the tool ran and found nothing — including
/// person refusals. `Undecided`: the model failed to decide how to
/// look the question up, even after the corrective retry.
/// `Unavailable`: the inference endpoint is down or warming.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Answered,
    NoTool,
    NoMatch,
    Undecided,
    Unavailable,
}

/// The language the form's answer text is rendered in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    Fr,
}

/// What one row of the form presents: a single message, a person
/// card, or a whole conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowKind {
    Message,
    Person,
    Conversation,
}

/// One typed row of a form; row kinds fill different field subsets.
/// `sender_address` disambiguates same-display-name senders beside
/// the display name. `message_count` is the sender-list rollup's
/// per-sender volume; message rows leave it unset. `group` is the
/// sender-list adjacency ordinal: rows sharing one sit next to each
/// other; every other path leaves it unset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormRow {
    pub kind: RowKind,
    pub subject: Option<String>,
    pub sender_display: Option<String>,
    #[serde(default)]
    pub sender_address: Option<String>,
    pub date_unix_s: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
}

/// Totals for count answers, plus the raw scope fields the count ran
/// under — the renderer restates the scope, not just the numbers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CountBreakdown {
    pub total: u64,
    pub unread: u64,
    #[serde(default)]
    pub sender: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub since_days: Option<u32>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub mailbox: Option<String>,
}

/// One interpretation line, anchored to a row by index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteLine {
    pub row_index: u32,
    pub text: String,
}

/// What a typed answer value holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueKind {
    Date,
    Number,
    Text,
}

/// One typed answer value: exactly the payload matching `kind` is
/// present — `date` as an ISO "YYYY-MM-DD" string so the envelope
/// stays plain JSON on every surface — and the other two stay None.
/// `is_valid` enforces that pairing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormValue {
    pub kind: ValueKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

// Constructors and the validity check await their first producer;
// the contract is exercised by tests only until then.
#[cfg_attr(not(test), allow(dead_code))]
impl FormValue {
    pub fn date(date: &str) -> Self {
        Self {
            kind: ValueKind::Date,
            date: Some(date.to_string()),
            number: None,
            text: None,
        }
    }

    pub fn number(number: f64) -> Self {
        Self {
            kind: ValueKind::Number,
            date: None,
            number: Some(number),
            text: None,
        }
    }

    pub fn text(text: &str) -> Self {
        Self {
            kind: ValueKind::Text,
            date: None,
            number: None,
            text: Some(text.to_string()),
        }
    }

    /// True when exactly the payload matching `kind` is present; a
    /// date value must additionally parse as "YYYY-MM-DD", a number
    /// must be finite (NaN/infinity would serialize as JSON null).
    pub fn is_valid(&self) -> bool {
        match self.kind {
            ValueKind::Date => {
                self.number.is_none()
                    && self.text.is_none()
                    && self
                        .date
                        .as_deref()
                        .is_some_and(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok())
            }
            ValueKind::Number => {
                self.date.is_none()
                    && self.text.is_none()
                    && self.number.is_some_and(|n| n.is_finite())
            }
            ValueKind::Text => self.date.is_none() && self.number.is_none() && self.text.is_some(),
        }
    }
}

/// One typed answer to an ask: everything a renderer needs, with no
/// prose generation required.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerForm {
    pub outcome: Outcome,
    pub lang: Lang,
    /// The router tool name that produced the form ("search_mail",
    /// "count_mail", "answer_directly").
    pub tool: Option<String>,
    #[serde(default)]
    pub rows: Vec<FormRow>,
    pub counts: Option<CountBreakdown>,
    /// Set on the direct-answer path (chit-chat) and as the
    /// automated-mail sentence of a plain sender-list answer; row-
    /// and count-backed forms leave it empty.
    pub plain_text: Option<String>,
    #[serde(default)]
    pub notes: Vec<NoteLine>,
    /// How many model-picked rows were ignored as unbacked; zero
    /// while rows come from retrieval only.
    #[serde(default)]
    pub dropped_rows: u32,
    /// The typed answer value (a date, an amount, or a verbatim
    /// quoted text) the form's rows or counts answer with; None
    /// while no producer fills it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<FormValue>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_and_lang_serialize_to_snake_case() {
        assert_eq!(
            serde_json::to_value(Outcome::Answered).unwrap(),
            serde_json::json!("answered")
        );
        assert_eq!(
            serde_json::to_value(Outcome::NoTool).unwrap(),
            serde_json::json!("no_tool")
        );
        assert_eq!(
            serde_json::to_value(Outcome::NoMatch).unwrap(),
            serde_json::json!("no_match")
        );
        assert_eq!(
            serde_json::to_value(Outcome::Undecided).unwrap(),
            serde_json::json!("undecided")
        );
        assert_eq!(
            serde_json::to_value(Outcome::Unavailable).unwrap(),
            serde_json::json!("unavailable")
        );
        assert_eq!(
            serde_json::to_value(Lang::En).unwrap(),
            serde_json::json!("en")
        );
        assert_eq!(
            serde_json::to_value(Lang::Fr).unwrap(),
            serde_json::json!("fr")
        );
    }

    #[test]
    fn row_kind_serializes_snake_case() {
        assert_eq!(
            serde_json::to_value(RowKind::Message).unwrap(),
            serde_json::json!("message")
        );
        assert_eq!(
            serde_json::to_value(RowKind::Person).unwrap(),
            serde_json::json!("person")
        );
        assert_eq!(
            serde_json::to_value(RowKind::Conversation).unwrap(),
            serde_json::json!("conversation")
        );
    }

    #[test]
    fn full_form_round_trips_with_camel_case_fields() {
        let form = AnswerForm {
            outcome: Outcome::Answered,
            lang: Lang::En,
            tool: Some("search_mail".to_string()),
            rows: vec![
                FormRow {
                    kind: RowKind::Message,
                    subject: Some("Contract".to_string()),
                    sender_display: Some("Sarah Chen".to_string()),
                    sender_address: Some("sarah@x.test".to_string()),
                    date_unix_s: Some(1_740_000_000),
                    message_count: None,
                    group: None,
                },
                FormRow {
                    kind: RowKind::Person,
                    subject: None,
                    sender_display: Some("Sarah Chen".to_string()),
                    sender_address: Some("sarah@x.test".to_string()),
                    date_unix_s: None,
                    message_count: Some(3),
                    group: Some(1),
                },
                FormRow {
                    kind: RowKind::Conversation,
                    subject: Some("Re: Contract".to_string()),
                    sender_display: None,
                    sender_address: None,
                    date_unix_s: Some(1_740_008_600),
                    message_count: None,
                    group: None,
                },
            ],
            counts: Some(CountBreakdown {
                total: 42,
                unread: 7,
                sender: None,
                to: None,
                since_days: None,
                unread_only: false,
                mailbox: None,
            }),
            plain_text: Some("Hello! What can I help you find?".to_string()),
            notes: vec![NoteLine {
                row_index: 0,
                text: "newest first".to_string(),
            }],
            dropped_rows: 2,
            value: None,
        };
        let json = serde_json::to_value(&form).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "outcome": "answered",
                "lang": "en",
                "tool": "search_mail",
                "rows": [
                    {
                        "kind": "message",
                        "subject": "Contract",
                        "senderDisplay": "Sarah Chen",
                        "senderAddress": "sarah@x.test",
                        "dateUnixS": 1740000000
                    },
                    {
                        "kind": "person",
                        "subject": null,
                        "senderDisplay": "Sarah Chen",
                        "senderAddress": "sarah@x.test",
                        "dateUnixS": null,
                        "messageCount": 3,
                        "group": 1
                    },
                    {
                        "kind": "conversation",
                        "subject": "Re: Contract",
                        "senderDisplay": null,
                        "senderAddress": null,
                        "dateUnixS": 1740008600
                    }
                ],
                "counts": {
                    "total": 42,
                    "unread": 7,
                    "sender": null,
                    "to": null,
                    "sinceDays": null,
                    "unreadOnly": false,
                    "mailbox": null
                },
                "plainText": "Hello! What can I help you find?",
                "notes": [{ "rowIndex": 0, "text": "newest first" }],
                "droppedRows": 2
            })
        );
        let back: AnswerForm = serde_json::from_value(json).unwrap();
        assert_eq!(back, form);
    }

    #[test]
    fn minimal_json_decodes_with_defaults() {
        let form: AnswerForm =
            serde_json::from_str(r#"{"outcome":"no_match","lang":"fr"}"#).unwrap();
        assert_eq!(
            form,
            AnswerForm {
                outcome: Outcome::NoMatch,
                lang: Lang::Fr,
                tool: None,
                rows: Vec::new(),
                counts: None,
                plain_text: None,
                notes: Vec::new(),
                dropped_rows: 0,
                value: None,
            }
        );
    }

    /// Slice-1 rows predate message_count and group: their JSON must
    /// keep decoding, and a row without either never re-serializes
    /// the fields.
    #[test]
    fn legacy_rows_decode_without_message_count_and_omit_it() {
        let row: FormRow = serde_json::from_str(
            r#"{"kind":"message","subject":"S","senderDisplay":"D","dateUnixS":null}"#,
        )
        .unwrap();
        assert_eq!(row.message_count, None);
        assert_eq!(row.group, None);
        let json = serde_json::to_string(&row).unwrap();
        assert!(!json.contains("messageCount"), "{json}");
        assert!(!json.contains("group"), "{json}");
        let counted: FormRow = serde_json::from_str(
            r#"{"kind":"person","subject":null,"senderDisplay":"D","dateUnixS":null,"messageCount":7,"group":2}"#,
        )
        .unwrap();
        assert_eq!(counted.message_count, Some(7));
        assert_eq!(counted.group, Some(2));
    }

    /// Counts JSON carrying only the two numbers still decodes:
    /// every scope field defaults when absent.
    #[test]
    fn counts_breakdown_decodes_the_legacy_two_field_shape() {
        let counts: CountBreakdown = serde_json::from_str(r#"{"total":3,"unread":1}"#).unwrap();
        assert_eq!(
            counts,
            CountBreakdown {
                total: 3,
                unread: 1,
                sender: None,
                to: None,
                since_days: None,
                unread_only: false,
                mailbox: None,
            }
        );
    }

    /// Forms serialized before the value slot existed keep decoding,
    /// and a valueless form never re-serializes the field.
    #[test]
    fn legacy_form_json_without_value_decodes_and_omits_it() {
        let form: AnswerForm =
            serde_json::from_str(r#"{"outcome":"answered","lang":"en","droppedRows":0}"#).unwrap();
        assert_eq!(form.value, None);
        let json = serde_json::to_string(&form).unwrap();
        assert!(!json.contains("value"), "{json}");
    }

    /// Each kind serializes to exactly its kind tag plus its one
    /// payload — absent payloads never appear in the JSON.
    #[test]
    fn form_value_serializes_exactly_the_payload_its_kind_carries() {
        let date = FormValue::date("2026-11-15");
        assert_eq!(
            serde_json::to_value(&date).unwrap(),
            serde_json::json!({"kind": "date", "date": "2026-11-15"})
        );
        let number = FormValue::number(1450.0);
        assert_eq!(
            serde_json::to_value(&number).unwrap(),
            serde_json::json!({"kind": "number", "number": 1450.0})
        );
        let text = FormValue::text("1,450.00 EUR");
        assert_eq!(
            serde_json::to_value(&text).unwrap(),
            serde_json::json!({"kind": "text", "text": "1,450.00 EUR"})
        );
        for value in [date, number, text] {
            let back: FormValue =
                serde_json::from_value(serde_json::to_value(&value).unwrap()).unwrap();
            assert_eq!(back, value);
        }
    }

    /// The kind/payload pairing is strict: a constructor round-trip
    /// is valid, any crossed or missing payload is not, and a date
    /// value must parse as "YYYY-MM-DD".
    #[test]
    fn form_value_validity_requires_exactly_the_matching_payload() {
        assert!(FormValue::date("2026-11-15").is_valid());
        assert!(FormValue::number(-0.5).is_valid());
        assert!(FormValue::text("quotable").is_valid());

        let crossed = FormValue {
            kind: ValueKind::Date,
            date: Some("2026-11-15".to_string()),
            number: Some(1450.0),
            text: None,
        };
        assert!(!crossed.is_valid());
        let wrong_kind = FormValue {
            kind: ValueKind::Text,
            date: Some("2026-11-15".to_string()),
            number: None,
            text: None,
        };
        assert!(!wrong_kind.is_valid());
        let empty = FormValue {
            kind: ValueKind::Number,
            date: None,
            number: None,
            text: None,
        };
        assert!(!empty.is_valid());
        let bad_date = FormValue::date("15/11/2026");
        assert!(!bad_date.is_valid());
        let not_a_date = FormValue::date("2026-13-40");
        assert!(!not_a_date.is_valid());
    }

    /// A Number value must carry a finite payload: NaN and the
    /// infinities serialize as JSON null, so blessing them valid would
    /// put a contract violation through the validity check. Built via
    /// struct literal — the constructor accepts anything, the check is
    /// what must refuse.
    #[test]
    fn form_value_validity_rejects_non_finite_number_payloads() {
        for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let value = FormValue {
                kind: ValueKind::Number,
                date: None,
                number: Some(number),
                text: None,
            };
            assert!(!value.is_valid(), "{number} must not validate");
        }
        assert!(FormValue::number(-0.5).is_valid());
        assert!(FormValue::number(f64::MIN).is_valid());
    }
}
