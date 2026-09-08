use std::time::Duration;

/// What the expander needs from a model: one structured completion.
/// The trait exists so tests run against a canned fake — no real model
/// in any test.
pub trait GlmClient {
    fn complete_json(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        thinking: bool,
    ) -> Result<String, GlmError>;
}

#[derive(Debug, thiserror::Error)]
pub enum GlmError {
    #[error("transport: {0}")]
    Transport(String),
    #[error("http {status}: {body}")]
    Http { status: u16, body: String },
    #[error("no API key: set ZAI_API_KEY (or Z_AI_API_KEY / GLM_API_KEY)")]
    NoApiKey,
}

pub struct ZaiClient {
    http: ureq::Agent,
    api_key: String,
    model: String,
}

/// The z.ai coding-plan endpoint — the coding-plan key is NOT valid on the
/// standard /api/paas/v4 base (it answers 1113 insufficient-balance there).
const ENDPOINT: &str = "https://api.z.ai/api/coding/paas/v4/chat/completions";
const MAX_ATTEMPTS: u32 = 3;

impl ZaiClient {
    pub fn from_env() -> Result<Self, GlmError> {
        let api_key = ["AM_EVAL_GLM_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"]
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .ok_or(GlmError::NoApiKey)?;
        Ok(ZaiClient {
            http: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(600))
                .build(),
            api_key,
            model: "glm-5.3".to_string(),
        })
    }

    fn call_once(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        thinking: bool,
    ) -> Result<String, GlmError> {
        let body = serde_json::json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user}
            ],
            "temperature": temperature,
            "thinking": {"type": if thinking { "enabled" } else { "disabled" }},
            "response_format": {"type": "json_object"},
            "max_tokens": 32768
        });
        let response = self
            .http
            .post(ENDPOINT)
            .set("Authorization", &format!("Bearer {}", self.api_key))
            .send_json(body)
            .map_err(|e| match e {
                ureq::Error::Status(status, response) => {
                    let body = response
                        .into_string()
                        .unwrap_or_else(|_| String::from("<no body>"));
                    GlmError::Http { status, body }
                }
                other => GlmError::Transport(other.to_string()),
            })?;
        let text = response
            .into_string()
            .map_err(|e| GlmError::Transport(e.to_string()))?;
        let parsed: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| GlmError::Transport(e.to_string()))?;
        Ok(parsed["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string())
    }
}

impl GlmClient for ZaiClient {
    fn complete_json(
        &self,
        system: &str,
        user: &str,
        temperature: f64,
        thinking: bool,
    ) -> Result<String, GlmError> {
        let mut delay = Duration::from_secs(15);
        let mut last = None;
        for _ in 0..MAX_ATTEMPTS {
            match self.call_once(system, user, temperature, thinking) {
                Ok(text) => return Ok(text),
                Err(
                    err @ (GlmError::Http { status: 429, .. } | GlmError::Http { status: 503, .. }),
                ) => {
                    eprintln!("rate-limited, retrying in {delay:?}");
                    last = Some(err);
                    std::thread::sleep(delay);
                    delay *= 2;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or(GlmError::Transport("retries exhausted".into())))
    }
}
