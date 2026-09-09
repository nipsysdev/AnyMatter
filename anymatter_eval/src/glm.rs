use std::time::Duration;

/// What the expander needs from a model: one structured completion.
/// The trait exists so tests run against a canned fake — no real model
/// in any test. Send + Sync so the runner can share one client across
/// worker threads.
pub trait GlmClient: Send + Sync {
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
    #[error("truncated: response hit max_tokens")]
    Truncated,
    #[error("200 response carried no message content")]
    EmptyContent,
    #[error("no API key: set AM_EVAL_GLM_KEY (or ZAI_API_KEY / Z_AI_API_KEY / GLM_API_KEY)")]
    NoApiKey,
}

/// One POST to the chat-completions endpoint, returning the raw response
/// body. The seam exists so the retry ladder runs in tests against a
/// scripted transport — no real HTTP in any test.
pub trait Transport: Send + Sync {
    fn request(&self, body: &serde_json::Value) -> Result<String, GlmError>;
}

struct UreqTransport {
    http: ureq::Agent,
    api_key: String,
}

impl Transport for UreqTransport {
    fn request(&self, body: &serde_json::Value) -> Result<String, GlmError> {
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
        response
            .into_string()
            .map_err(|e| GlmError::Transport(e.to_string()))
    }
}

/// Pause between retry attempts; injectable so tests can record backoff
/// instead of really sleeping.
pub trait Sleeper: Send + Sync {
    fn sleep(&self, duration: Duration);
}

struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

pub struct ZaiClient {
    transport: Box<dyn Transport>,
    sleeper: Box<dyn Sleeper>,
    model: String,
}

/// The z.ai coding-plan endpoint — the coding-plan key is NOT valid on the
/// standard /api/paas/v4 base (it answers 1113 insufficient-balance there).
const ENDPOINT: &str = "https://api.z.ai/api/coding/paas/v4/chat/completions";
const MAX_ATTEMPTS: u32 = 3;

impl ZaiClient {
    /// The one place the served model name lives; request bodies and
    /// the generation index must never disagree about it.
    pub const MODEL: &str = "glm-5.3";

    pub fn from_env() -> Result<Self, GlmError> {
        let api_key = [
            "AM_EVAL_GLM_KEY",
            "ZAI_API_KEY",
            "Z_AI_API_KEY",
            "GLM_API_KEY",
        ]
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .ok_or(GlmError::NoApiKey)?;
        Ok(ZaiClient {
            transport: Box::new(UreqTransport {
                http: ureq::AgentBuilder::new()
                    .timeout(Duration::from_secs(600))
                    .build(),
                api_key,
            }),
            sleeper: Box::new(ThreadSleeper),
            model: Self::MODEL.to_string(),
        })
    }

    pub fn with_transport(transport: Box<dyn Transport>, sleeper: Box<dyn Sleeper>) -> Self {
        ZaiClient {
            transport,
            sleeper,
            model: Self::MODEL.to_string(),
        }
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
        let started = std::time::Instant::now();
        eprintln!(
            "[glm] -> {} (payload {} bytes)",
            self.model,
            body.get("messages")
                .map(|m| m.to_string().len())
                .unwrap_or(0)
        );
        let text = self.transport.request(&body)?;
        let parsed: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| GlmError::Transport(e.to_string()))?;
        let choice = &parsed["choices"][0];
        let finish = choice["finish_reason"].as_str().unwrap_or("<none>");
        let tokens = parsed["usage"]["completion_tokens"].as_u64().unwrap_or(0);
        eprintln!(
            "[glm] <- 200 in {:.0}s, {tokens} completion tokens, finish {finish}",
            started.elapsed().as_secs_f64()
        );
        if finish == "length" {
            return Err(GlmError::Truncated);
        }
        choice["message"]["content"]
            .as_str()
            .filter(|content| !content.is_empty())
            .map(str::to_string)
            .ok_or(GlmError::EmptyContent)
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
        // The server drops idle keep-alive connections, so reused
        // connections can reset mid-request; transient 500s and 429s are
        // routine. All of them get the same bounded backoff ladder.
        let mut delay = Duration::from_secs(15);
        let mut last = None;
        for attempt in 1..=MAX_ATTEMPTS {
            match self.call_once(system, user, temperature, thinking) {
                Ok(text) => return Ok(text),
                Err(err) => {
                    // Deterministic failures (bad key, truncation, empty
                    // content) never benefit from retries; transient gateway
                    // statuses and transport resets get the ladder.
                    let retryable = matches!(
                        &err,
                        GlmError::Http { status: 429, .. }
                            | GlmError::Http { status: 500, .. }
                            | GlmError::Http { status: 502, .. }
                            | GlmError::Http { status: 503, .. }
                            | GlmError::Http { status: 504, .. }
                            | GlmError::Transport(_)
                    ) && attempt < MAX_ATTEMPTS;
                    if !retryable {
                        return Err(err);
                    }
                    eprintln!("[glm] attempt {attempt} failed ({err}), retrying in {delay:?}");
                    last = Some(err);
                    self.sleeper.sleep(delay);
                    delay *= 2;
                }
            }
        }
        Err(last.unwrap_or(GlmError::Transport("retries exhausted".into())))
    }
}
