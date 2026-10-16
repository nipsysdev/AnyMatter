//! RFC 5322 + mboxrd emission: world file + frozen bodies ->
//! `corpus.mbox` + `sent.mbox` (the owner's sent mail).
//! Byte-deterministic: every rendering choice derives from the scenario
//! seed, never from wall-clock or memory state.
//!
//! Layout: `encode` (RFC 2047 + transfer encodings), `dates` (the one
//! instant->header conversion point), `message` (the explicit builder
//! and MIME part tree), `threading` (identity + References truth),
//! then `headers` (the per-type header matrix), `received` (the
//! receiver trace layer), `ical` (text/calendar), `html` (the
//! deterministic per-family HTML dressing step), `selection` (the
//! per-mail HTML shape resolution over the world's per-org config),
//! `mbox_io` (container), `emit` (world -> corpus), and last
//! `roundtrip` (mail-parser validation).

pub mod dates;
pub mod emit;
pub mod encode;
pub mod headers;
pub mod html;
pub mod ical;
pub mod mbox_io;
pub mod message;
pub mod received;
pub mod roundtrip;
pub mod selection;
pub mod threading;

pub use crate::generate::compile::mint_otp;
pub use crate::generate::validate::otp_code_present;
pub use dates::{local_offset_at, rfc5322_date};
pub use emit::{
    composed_bodies, emit, load_bodies_dir, mailbox_of, EmissionInputs, EmitError, EmittedCorpus,
    EmittedMessage, FrozenBody, Mailbox,
};
pub use encode::{
    base64_encode, base64_wrap, choose_transfer, encode_words, is_seven_bit_safe,
    needs_word_encoding, quoted_printable, TransferEncoding,
};
pub use headers::{
    attachment_payload, boundary, delivery_status_body, esp_envelope, esp_pick, is_dsn,
    is_esp_mail, is_ooo, pick_wrapped, plan_for, BodyShape, Envelope, MailPlan, SubjectRule,
};
pub use html::{encode_windows_1252, render as render_html, HtmlCharset, HtmlFamily, OrgParams};
pub use ical::{method_word, render as render_ical};
pub use mbox_io::{
    escape_from_lines, from_line, read_mboxrd, unescape_from_line, write_mboxrd, MboxEntry,
    MboxMessage,
};
pub use message::{fold_header, Address, Message, MultipartSubtype, Part};
pub use received::{receiver_hosts, sender_zone, trace_for, ReceiverHosts, TraceLayer};
pub use roundtrip::{validate, validate_mbox_roundtrip, validate_structure, RoundtripFailure};
pub use selection::{resolved_shapes, shape_overrides, ResolvedShape};
pub use threading::{
    message_id_for, message_id_from_parts, sender_domain, strip_reply_prefix, subject_plan,
    ThreadMap,
};
