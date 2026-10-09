use super::exemplars::Exemplar;
use super::spec::{Anchor, BodyEnvelope, EmailJob, ParticipantRole};
use super::validate::prose_dates;
use crate::expand::skeleton::voice;
use crate::schema::{EmailClass, Language, OtpFormat, OtpPlacement, Persona, World};

/// Everything one render needs: the job (spec card plus context
/// pack), the sender's dossier only, one exemplar, and at most the
/// immediately-previous email of the thread.
pub struct PromptInputs<'a> {
    pub job: &'a EmailJob,
    pub sender_dossier: Option<&'a Persona>,
    pub exemplar: Option<&'a Exemplar>,
    pub previous_email: Option<&'a BodyEnvelope>,
}

pub struct RenderedPrompt {
    pub system: String,
    pub user: String,
}

const SYSTEM_PROMPT: &str = "You write one realistic email inside a fictional workplace corpus for an email-client benchmark. Stay in character; the recipient is real to you. Never mention being synthetic, an AI, a model, a benchmark, or a scenario, and never refer to this email as synthetic or AI-generated.

Hard rules:
- Use every participant name and address exactly as the spec gives it — including unusual prefixes like \"Me\", \"Dr.\" or \"M.\", spelled exactly as shown. Never invent a person, address, organization, product, or event; the cast list is the whole universe.
- Never use a name or form from the Do-Not-Use list.
- Include every Required fact. Where a literal is quoted, write it exactly as quoted.
- Never mention anything on the Forbidden list: no future values, no dates past this email.
- Write dates exactly as given — the ISO form or the prose form shown.
- Write dates inside prose as words (\"12 March 2026\", \"12 mars 2026\" in French) — never as 2026-03-12 — unless the email is machine-generated (then the format given wins).
- Match the style slot: length band, formality, greeting and sign-off family, typo budget, phone-sent.
- Write the body as plain prose a person would type. No markdown and no bullet-point scaffolding unless the spec asks for a footer or a table.
- Write in the email's language. When the spec says French, write the whole email in French.
- Output ONLY a JSON object: {\"subject\": string, \"body\": string, \"signature\": string|null}. The signature is a short personal sign-off block, only when the spec's style asks for one; otherwise it is null.";

pub fn render(inputs: &PromptInputs) -> RenderedPrompt {
    RenderedPrompt {
        system: SYSTEM_PROMPT.to_string(),
        user: user_prompt(inputs),
    }
}

/// The sender's dossier, when the sender is a person with a linked
/// persona. Only the sender's dossier ever enters a prompt — full-cast
/// dossiers bleed voices into each other.
pub fn dossier_for<'a>(world: &'a World, job: &EmailJob) -> Option<&'a Persona> {
    let sender_id = job.email.sender.person.as_deref()?;
    let persona_id = world
        .cast
        .people
        .iter()
        .find(|person| person.id == sender_id)?
        .persona
        .as_deref()?;
    world
        .personas
        .iter()
        .find(|persona| persona.id == persona_id)
}

fn user_prompt(inputs: &PromptInputs) -> String {
    let job = inputs.job;
    let mut out = String::new();
    list_section(
        &mut out,
        "Cast",
        "The whole cast of this world. Never invent anyone beyond it.",
        &job.context.cast_directory,
    );
    list_section(
        &mut out,
        "Matters",
        "The open matters this mail may touch.",
        &job.context.matters,
    );
    list_section(
        &mut out,
        "Timeline so far",
        "Everything that has happened up to and including this email's date.",
        &job.context.timeline,
    );
    thread_section(&mut out, inputs);
    spec_section(&mut out, job, inputs.sender_dossier);
    if let Some(dossier) = inputs.sender_dossier {
        voice_section(&mut out, dossier);
    }
    if let Some(exemplar) = inputs.exemplar {
        out.push_str(
            "## Reference (style grounding only — its cast/products are NOT your world)\n",
        );
        push_block(&mut out, &exemplar.text);
    }
    out
}

fn list_section(out: &mut String, title: &str, lead: &str, lines: &[String]) {
    out.push_str(&format!("## {title}\n{lead}\n"));
    if lines.is_empty() {
        out.push_str("(none)\n\n");
        return;
    }
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
}

fn thread_section(out: &mut String, inputs: &PromptInputs) {
    let job = inputs.job;
    out.push_str("## Thread so far\n");
    if job.context.thread_state.is_empty() {
        out.push_str("(this email starts the thread)\n");
    } else {
        for line in &job.context.thread_state {
            out.push_str(line);
            out.push('\n');
        }
    }
    if job.spec.position_in_thread > 0 {
        if let Some(previous) = inputs.previous_email {
            out.push_str("\n### Previous email (verbatim)\n");
            push_block(
                out,
                &format!("Subject: {}\n\n{}", previous.subject, previous.body),
            );
        }
    }
    out.push('\n');
}

fn spec_section(out: &mut String, job: &EmailJob, dossier: Option<&Persona>) {
    let spec = &job.spec;
    let email = &job.email;
    out.push_str("## Your spec\n");
    for directive in &spec.aliases {
        let label = match directive.role {
            ParticipantRole::Sender => "From",
            ParticipantRole::To => "To",
            ParticipantRole::Cc => "Cc",
            ParticipantRole::ReplyTo => "Reply-To",
        };
        out.push_str(&format!(
            "{label}: {} <{}>\n",
            directive.display, directive.address
        ));
    }
    out.push_str(&format!("Subject: {}\n", spec.subject_brief));
    if email.language == Language::Fr && spec.subject_pinned.is_none() {
        out.push_str(
            "Subject language: write the subject in French with its natural accents \
             (é, è, à, ç, ô) wherever the words call for them.\n",
        );
    }
    if let Some(directive) = subject_shape_directive(&email.style_slot.subject_shape, &email.id) {
        out.push_str(&format!("Subject shape: {directive}.\n"));
    }
    out.push_str("Body guidance:\n");
    let slot = &email.style_slot;
    for line in &spec.body_guidance {
        out.push_str(&format!("- {line}\n"));
    }
    out.push_str("- Never name people or organizations that are not this email's participants.\n");
    if email.class == EmailClass::Personal && !spec.cold_shape {
        out.push_str(&format!("- {}\n", signoff_directive(&slot.signoff_family)));
        // A designated sender alias that the draft must carry reads
        // most naturally as the signature line — formal correspondents
        // sign with their titled form.
        if let Some(sender) = spec
            .aliases
            .iter()
            .find(|directive| directive.role == ParticipantRole::Sender && directive.distinctive)
        {
            out.push_str(&format!(
                "- Signature: below the sign-off, sign with the exact form \
                 '{}' alone.\n",
                sender.display
            ));
        }
    }
    let mut style = format!(
        "{}-{} words, {} formality",
        slot.length_words.0, slot.length_words.1, slot.formality
    );
    style.push_str(", ");
    style.push_str(&greeting_directive(&slot.greeting_family));
    if slot.typo_budget >= 1 {
        style.push_str(&format!(
            ", you may include up to {} natural typos (dropped apostrophe, transposed letters) — never more",
            slot.typo_budget
        ));
    }
    if let Some(dossier) = dossier {
        let fingerprint = voice::persona_voice_fingerprint(&dossier.id);
        style.push_str(&format!(
            ", voice: {}",
            voice::fingerprint_instruction(fingerprint)
        ));
    }
    style.push_str(&format!(", {}.\n", phone_sent(slot.phone_sent)));
    out.push_str(&format!("Style: {style}"));
    out.push_str(&format!("Language: {}.\n", language_word(email.language)));
    if let Some(directive) = &spec.otp {
        out.push_str(&format!(
            "OTP: the code is `{}`, a bare {} code with no separators and no neighboring digits, placed in the {}.\n",
            directive.code,
            otp_format_word(directive.format),
            otp_placement_word(directive.placement),
        ));
    }
    out.push_str("Required facts:\n");
    for anchor in &spec.required {
        match anchor {
            Anchor::Value { key, exact, .. } => {
                // A date-valued anchor on human mail must be written as
                // words; quoting the ISO literal here teaches the exact
                // form the ISO-in-prose check rejects. The thread id
                // stays out of the wording: bodies that quote it leak
                // internal scheme into prose (the Ledgerly account
                // defect), and the key alone disambiguates — a card's
                // required facts only ever cover the email's own thread.
                let prose = chrono::NaiveDate::parse_from_str(exact, "%Y-%m-%d")
                    .ok()
                    .and_then(|date| {
                        prose_dates(date).first().cloned()
                    });
                let directive = match prose {
                    Some(prose) => format!(
                        "State that the {key} is exactly \"{prose}\" — written as words like that, never as the ISO digits {exact}"
                    ),
                    None => format!("State that the {key} is exactly `{exact}`"),
                };
                out.push_str(&format!("- {directive}.\n"));
            }
            Anchor::EventDate { event_id, date } => {
                let prose = prose_dates(*date).first().cloned().unwrap_or_default();
                out.push_str(&format!(
                    "- The date of {event_id} is {date} (ISO); the prose form \"{prose}\" is also fine.\n"
                ));
            }
            Anchor::OtpCode { .. } => {}
            Anchor::AttachmentName { filename } => out.push_str(&format!(
                "- An attachment named `{filename}` rides this email; reference it by that exact filename.\n"
            )),
            Anchor::Mention {
                entity_id,
                accepted_forms,
            } => {
                // A collision twin can forbid a surface this mention
                // accepts; quoting it would contradict the Do-Not-Use
                // list, so only unambiguous forms reach the prompt.
                let quotable: Vec<&String> = accepted_forms
                    .iter()
                    .filter(|form| {
                        !spec.forbidden_aliases
                            .iter()
                            .any(|forbidden| forbidden.surface == **form)
                    })
                    .collect();
                let forms = if quotable.is_empty() {
                    accepted_forms.iter().collect::<Vec<&String>>()
                } else {
                    quotable
                };
                out.push_str(&format!(
                    "- Mention cast member {entity_id} using exactly one of these forms: {}.\n",
                    forms
                        .iter()
                        .map(|form| format!("\"{form}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    if spec.forbidden_aliases.is_empty() && spec.forbidden.is_empty() {
        return;
    }
    out.push_str("Do-Not-Use list:\n");
    for forbidden in &spec.forbidden_aliases {
        out.push_str(&format!(
            "- Never write the name \"{}\" — {}.\n",
            forbidden.surface,
            forbidden.reason.as_str()
        ));
    }
    for anchor in &spec.forbidden {
        match anchor {
            Anchor::Value { key, thread, exact } => out.push_str(&format!(
                "- Never state `{exact}` — a future value of {thread}/{key} that must not appear yet.\n"
            )),
            Anchor::EventDate { event_id, date } => out.push_str(&format!(
                "- Never mention the date of {event_id} ({date}) — it happens after this email.\n"
            )),
            _ => {}
        }
    }
    out.push('\n');
}

fn voice_section(out: &mut String, dossier: &Persona) {
    out.push_str("## Your voice\nFacts about you:\n");
    for fact in &dossier.facts {
        out.push_str(&format!("- {fact}\n"));
    }
    if !dossier.relationships.is_empty() {
        out.push_str("Relationships:\n");
        for relationship in &dossier.relationships {
            out.push_str(&format!(
                "- With {}: {}.\n",
                relationship.with, relationship.label
            ));
        }
    }
    out.push_str("How you write — imitate these samples, including their length and rhythm:\n");
    for sample in &dossier.writing_samples {
        push_block(out, sample);
    }
}

fn push_block(out: &mut String, block: &str) {
    out.push_str(block.trim_end_matches('\n'));
    out.push_str("\n\n");
}

fn phone_sent(phone: bool) -> &'static str {
    if phone {
        "sent from a phone"
    } else {
        "sent from a desktop"
    }
}

/// Greeting families rendered as instructions the model can follow
/// directly; legacy family names from pre-v2 worlds fold onto the
/// closest natural form, and unknown families fall back to naming the
/// family so nothing degrades silently.
fn greeting_directive(family: &str) -> String {
    match family {
        "none" => "no greeting: open directly with the message content".to_string(),
        "bare_vocative" => {
            "open with the recipient's name as a vocative (e.g. 'Name, here is ...')".to_string()
        }
        "hi" | "hi_first" | "hi_full" => "open with a 'Hi <name>,' greeting".to_string(),
        "hey" => "open with a 'Hey <name>,' greeting".to_string(),
        "dear" | "dear_full" => "open 'Dear <name>,'".to_string(),
        "other" => "open with 'Hello'/'Good morning' style".to_string(),
        "bonjour" => "open with a 'Bonjour <name>,' greeting".to_string(),
        other => format!("greeting family \"{other}\""),
    }
}

/// Sign-off directives ride the Body guidance list as their own
/// bullet, separate from the Style run-on, so the model reads them as
/// an instruction about the body's last line rather than style
/// flavor. FR closers must also match the thread's register.
fn signoff_directive(family: &str) -> String {
    match family {
        "none" => "Sign-off: no sign-off — the last line is ordinary content, never a closer like \
             'Thanks' or 'Best'."
            .to_string(),
        "bare_name" => {
            "Sign-off: the last line is just your first name alone — no closer word before it."
                .to_string()
        }
        closer => {
            let lead = match closer {
                "thanks" => "Thanks,",
                "best" => "Best,",
                "cheers" => "Cheers,",
                "regards" => "Regards,",
                "other" => "Talk soon,",
                "merci" => "Merci,",
                "bien_a_vous" => "Bien à vous,",
                other => return format!("Sign-off: follow the sign-off family \"{other}\"."),
            };
            let mut line = format!(
                "Sign-off: the final line must OPEN with '{lead}' — your first name may follow \
                 on the same line or on the line below it, never alone."
            );
            if matches!(closer, "merci" | "bien_a_vous") {
                line.push_str(" Match the tu/vous register of the thread.");
            }
            line
        }
    }
}

/// Throwaway subject examples rotated by a stable hash of the email
/// id, so no single example stamps the whole ≤2-word population.
const LE2_EXAMPLES: [&str; 8] = [
    "quick one",
    "slides",
    "thursday",
    "invoice q3",
    "one thing",
    "the proofs",
    "friday list",
    "counter-offer",
];

/// Shape directives for subjects that must NOT simply restate the
/// note's first clause; every shape except the legacy default carries
/// one, and the ≤2-word family rotates its example.
fn subject_shape_directive(shape: &str, email_id: &str) -> Option<String> {
    match shape {
        "le_2_words" => {
            let example = LE2_EXAMPLES
                [(super::stable_hash(&[email_id]) % LE2_EXAMPLES.len() as u64) as usize];
            Some(format!(
                "at most two words, casual/throwaway — in the spirit of '{example}' but a DIFFERENT subject of your own; do not write '{example}'"
            ))
        }
        "words_3_5" => {
            Some("a plain three-to-five-word subject naming the thing and the action — not a full sentence".to_string())
        }
        "words_6_plus" => Some("a descriptive six-or-more-word summary".to_string()),
        "empty" => Some("leave the subject empty".to_string()),
        _ => None,
    }
}

fn language_word(language: Language) -> &'static str {
    match language {
        Language::En => "English",
        Language::Fr => "French",
    }
}

fn otp_format_word(format: OtpFormat) -> &'static str {
    match format {
        OtpFormat::Digits6 => "6-digit numeric",
        OtpFormat::Alnum8 => "8-character alphanumeric",
    }
}

fn otp_placement_word(placement: OtpPlacement) -> &'static str {
    match placement {
        OtpPlacement::Subject => "subject line",
        OtpPlacement::Body => "body",
    }
}
