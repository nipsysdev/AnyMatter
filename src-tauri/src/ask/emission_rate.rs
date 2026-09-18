//! Malformed-emission measurement for the ask router (story AC):
//! a fixed question battery — the ten northlight eval queries plus
//! five chit-chat questions, three repeats each — driven through the
//! CURRENT router seam against the live sidecar, reporting only
//! outcome counts. Questions are synthetic scenario text, so ids may
//! print; answers and raw model output never do (PII rule).
//!
//! Usage (from src-tauri/, sidecar already serving):
//! ```text
//! ANYMATTER_MLX_BASE_URL=http://127.0.0.1:PORT \
//!   cargo test --lib emission_rate_run -- --ignored --nocapture
//! ```
//! Record the printed counts in EMISSION-RATE.md at the repo root.

use std::time::Duration;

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

const REPEATS: usize = 3;

/// One outcome bucket per router call.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Emission {
    /// The model's reply parsed into a decision, untruncated.
    Clean,
    /// Parsed, but finish_reason was "length" (truncated source).
    Degraded,
    /// Unparseable output or transport error — today's flow would
    /// degrade to the keyword fallback.
    FallbackNeeded,
}

impl Emission {
    fn label(self) -> &'static str {
        match self {
            Emission::Clean => "clean",
            Emission::Degraded => "degraded",
            Emission::FallbackNeeded => "fallback-needed",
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

fn classify(reply: &Result<crate::mlx::complete::CompletionOutcome, String>) -> Emission {
    match reply {
        Err(_) => Emission::FallbackNeeded,
        Ok(outcome) => {
            let truncated = outcome.finish_reason.as_deref() == Some("length");
            match (
                super::router::parse_router_output(&outcome.content),
                truncated,
            ) {
                (Some(_), false) => Emission::Clean,
                (Some(_), true) => Emission::Degraded,
                (None, _) => Emission::FallbackNeeded,
            }
        }
    }
}

#[test]
#[ignore = "dev-machine: live sidecar + measurement run, prints counts"]
fn emission_rate_run() {
    let base = std::env::var("ANYMATTER_MLX_BASE_URL")
        .expect("ANYMATTER_MLX_BASE_URL is required (live sidecar)");
    let model = health_model(&base).expect("sidecar healthy at ANYMATTER_MLX_BASE_URL");

    let mut counts = std::collections::BTreeMap::new();
    for (group, battery) in [("northlight", &NORTHLIGHT[..]), ("chat", &CHAT[..])] {
        for (qi, question) in battery.iter().enumerate() {
            for repeat in 1..=REPEATS {
                let reply = crate::mlx::complete::complete_outcome(
                    &base,
                    &model,
                    &super::router::router_prompt(question),
                    super::ROUTER_MAX_TOKENS,
                    super::ROUTER_READ_TIMEOUT,
                    0.0,
                );
                let emission = classify(&reply);
                println!("{group}-Q{qi:02}#{repeat} {}", emission.label());
                *counts.entry((group, emission)).or_insert(0usize) += 1;
            }
        }
    }
    println!("emission-rate: model={model} repeats={REPEATS}");
    for group in ["northlight", "chat"] {
        for e in [
            Emission::Clean,
            Emission::Degraded,
            Emission::FallbackNeeded,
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
        NORTHLIGHT.len() * REPEATS + CHAT.len() * REPEATS
    );
}
