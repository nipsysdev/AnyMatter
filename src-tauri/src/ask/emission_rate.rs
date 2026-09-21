//! Malformed-emission measurement for the ask router: a fixed
//! question battery — the ten northlight eval queries, five
//! chit-chat questions, and three sender-list questions, three
//! repeats each — driven through the
//! router seam against the live sidecar, reporting only outcome
//! counts. Questions are synthetic scenario text, so ids may print;
//! answers and raw model output never do (PII rule).
//!
//! Usage (from src-tauri/, sidecar already serving):
//! ```text
//! ANYMATTER_MLX_BASE_URL=http://127.0.0.1:PORT \
//!   cargo test --lib emission_rate_run -- --ignored --nocapture
//! ```
//! Record the printed counts in EMISSION-RATE.md at the repo root.

use std::time::Duration;

use super::{is_loopback_base_url, Router as _};

/// The ten northlight scenario queries (world.yaml `queries:`),
/// verbatim — the eval's fixed question set.
const NORTHLIGHT: [&str; 10] = [
    "Who is Sarah Chen? Give their full name.",
    "Which Bob Reyes works at Meridian Bank?",
    "How many emails inform Halcyon rebrand?",
    "What is the final value of wire_cutoff in its thread?",
    "Which email opened the Halcyon rebrand work?",
    "Which organization issued the first purchase receipt in the archive?",
    "How many threads does the Fondation Rivière annual report span?",
    "What was the wire_cutoff before its final change in the thread?",
    "Qui est Amélie Lavoie ? Donnez son nom et son organisation.",
    "Who is Jean Perron, mentioned in the newsletter?",
];

/// Chit-chat / greeting shapes: the battery's no-action and
/// who-is-adjacent stress.
const CHAT: [&str; 5] = [
    "what can you do?",
    "who are you?",
    "hello!",
    "what's the weather tomorrow?",
    "thanks, that's all for now",
];

/// Sender-list shapes: the plain who-emailed-me question, the
/// terms-narrowed follow-up, and the French plain form — the
/// list_senders tool's emission coverage.
const SENDERS: [&str; 3] = [
    "Who emailed me this week?",
    "which of them mentioned the loft?",
    "Qui m'a écrit ce mois-ci ?",
];

const REPEATS: usize = 3;

/// One outcome bucket per routed question.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Emission {
    /// First-shot usable tool call, untruncated.
    Clean,
    /// Decided, but from a length-truncated reply.
    Degraded,
    /// Decided on the corrective retry.
    Retried,
    /// No usable tool call twice — honest couldn't-decide.
    Undecided,
    /// Transport failure — honest unavailability.
    Unavailable,
}

impl Emission {
    fn label(self) -> &'static str {
        match self {
            Emission::Clean => "clean",
            Emission::Degraded => "degraded",
            Emission::Retried => "retried",
            Emission::Undecided => "undecided",
            Emission::Unavailable => "unavailable",
        }
    }
}

fn health_model(base: &str) -> Option<String> {
    let body = ureq::get(&format!("{base}/health"))
        .timeout(Duration::from_secs(5))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&body).ok()?;
    if parsed.get("status").and_then(|s| s.as_str()) == Some("ok") {
        parsed
            .get("model")
            .and_then(|m| m.as_str())
            .map(String::from)
    } else {
        None
    }
}

fn classify(outcome: &super::RouteOutcome) -> Emission {
    match outcome {
        super::RouteOutcome::Unavailable => Emission::Unavailable,
        super::RouteOutcome::Undecided => Emission::Undecided,
        super::RouteOutcome::Decided {
            provenance,
            degraded,
            ..
        } => match (*degraded, *provenance) {
            (true, _) => Emission::Degraded,
            (false, super::ROUTE_RETRIED) => Emission::Retried,
            (false, _) => Emission::Clean,
        },
    }
}

#[test]
#[ignore = "dev-machine: live sidecar + measurement run, prints counts"]
fn emission_rate_run() {
    let base = std::env::var("ANYMATTER_MLX_BASE_URL")
        .expect("ANYMATTER_MLX_BASE_URL is required (live sidecar)");
    assert!(
        is_loopback_base_url(&base),
        "ANYMATTER_MLX_BASE_URL must be a loopback base URL: {base}"
    );
    let model = health_model(&base).expect("sidecar healthy at ANYMATTER_MLX_BASE_URL");

    let mut counts = std::collections::BTreeMap::new();
    for (group, battery) in [
        ("northlight", &NORTHLIGHT[..]),
        ("chat", &CHAT[..]),
        ("senders", &SENDERS[..]),
    ] {
        for (qi, question) in battery.iter().enumerate() {
            for repeat in 1..=REPEATS {
                let mut router = super::ToolsRouter {
                    base_url: &base,
                    model: &model,
                };
                let outcome = super::route_question(question, &mut router);
                let emission = classify(&outcome);
                println!("{group}-Q{qi:02}#{repeat} {}", emission.label());
                *counts.entry((group, emission)).or_insert(0usize) += 1;
            }
        }
    }
    println!("emission-rate: model={model} repeats={REPEATS}");
    for group in ["northlight", "chat", "senders"] {
        for e in [
            Emission::Clean,
            Emission::Degraded,
            Emission::Retried,
            Emission::Undecided,
            Emission::Unavailable,
        ] {
            println!(
                "emission-rate: {group} {} = {}",
                e.label(),
                counts.get(&(group, e)).copied().unwrap_or(0)
            );
        }
    }
    println!(
        "emission-rate: total = {}",
        (NORTHLIGHT.len() + CHAT.len() + SENDERS.len()) * REPEATS
    );
}

/// Corrective-retry probe against the real sidecar: scripts a failed
/// first turn through the router seam (it accepts the failed reply as
/// an argument) for both echo shapes — a prose reply and an invalid
/// tool call — and requires each retry request to come back HTTP 200
/// with a parseable outcome. Prints only whether each retry produced
/// a usable decision (PII rule: no reply text).
#[test]
#[ignore = "dev-machine: live sidecar required, drives one corrective retry per echo shape"]
fn corrective_retry_probe() {
    let base = std::env::var("ANYMATTER_MLX_BASE_URL")
        .expect("ANYMATTER_MLX_BASE_URL is required (live sidecar)");
    assert!(
        is_loopback_base_url(&base),
        "ANYMATTER_MLX_BASE_URL must be a loopback base URL: {base}"
    );
    let model = health_model(&base).expect("sidecar healthy at ANYMATTER_MLX_BASE_URL");
    let prompt = super::router_prompt("hello, thanks for being here");
    let prose_failure = super::CompletionOutcome {
        content: "Sure, happy to chat!".to_string(),
        finish_reason: Some("stop".to_string()),
        tool_calls: None,
    };
    let bad_tool_failure = super::tool_reply("delete_mail", r#"{"everything":true}"#);
    for (label, failed) in [
        ("prose-echo", prose_failure),
        ("tool-echo", bad_tool_failure),
    ] {
        let mut router = super::ToolsRouter {
            base_url: &base,
            model: &model,
        };
        // A non-2xx retry response surfaces as Err (fixed string);
        // Ok means HTTP 200 with a parseable outcome.
        let retried = router
            .call(
                &prompt,
                Some((&failed, super::router::corrective_instruction())),
            )
            .unwrap_or_else(|e| panic!("corrective retry ({label}) failed: {e}"));
        println!(
            "corrective-retry-probe: {label} usable_decision={}",
            super::decide(&retried).is_some()
        );
    }
}
