use crate::ask::router::missing_lang_instruction;
use crate::ask::router_call::{Responder, Router};
use crate::mlx::complete::CompletionOutcome;

/// Test-only reply builders shared by the ask tests and the
/// livecheck harness: tool_calls-shaped outcomes in the wire shape.
#[cfg(test)]
pub(crate) fn tool_reply(name: &str, arguments: &str) -> CompletionOutcome {
    CompletionOutcome {
        content: String::new(),
        finish_reason: Some("tool_calls".to_string()),
        tool_calls: Some(crate::mlx::complete::ToolCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        }),
    }
}

/// Test-only scripted router: pops one reply per call, recording how
/// many calls ran and how the corrective retry was framed.
#[cfg(test)]
pub(crate) struct FakeRouter {
    replies: Vec<Result<CompletionOutcome, String>>,
    pub(crate) calls: usize,
    pub(crate) retry_prompts: Vec<String>,
    pub(crate) corrective_instructions: Vec<&'static str>,
    pub(crate) corrective_argument_prefixes: Vec<String>,
}

#[cfg(test)]
impl FakeRouter {
    pub(crate) fn new(replies: Vec<Result<CompletionOutcome, String>>) -> Self {
        Self {
            replies,
            calls: 0,
            retry_prompts: Vec::new(),
            corrective_instructions: Vec::new(),
            corrective_argument_prefixes: Vec::new(),
        }
    }
}

#[cfg(test)]
impl Router for FakeRouter {
    fn call(
        &mut self,
        prompt: &str,
        corrective_for: Option<(&CompletionOutcome, &'static str)>,
    ) -> Result<CompletionOutcome, String> {
        self.calls += 1;
        if let Some((failed, instruction)) = corrective_for {
            self.retry_prompts.push(prompt.to_string());
            self.corrective_instructions.push(instruction);
            if let Some(call) = &failed.tool_calls {
                self.corrective_argument_prefixes
                    .push(call.arguments.clone());
            }
        }
        let wanted = match corrective_for {
            Some((_, instruction)) if instruction == missing_lang_instruction() => {
                "a missing-lang corrective retry"
            }
            Some(_) => "an unusable-call corrective retry",
            None => "a first router call",
        };
        if self.replies.is_empty() {
            // Shape-only message: the scripted strings are test data,
            // but naming the call class pinpoints which seam broke.
            return Err(format!(
                "no scripted replies left: call #{} wanted {wanted}",
                self.calls
            ));
        }
        self.replies.remove(0)
    }
}

pub(crate) struct FakeResponder {
    pub(crate) reply: &'static str,
    pub(crate) deltas: &'static [&'static str],
    pub(crate) called: bool,
    pub(crate) system: String,
    pub(crate) user: String,
}

pub(crate) fn unused_responder() -> FakeResponder {
    FakeResponder {
        reply: "",
        deltas: &[],
        called: false,
        system: String::new(),
        user: String::new(),
    }
}

impl Responder for FakeResponder {
    fn respond(
        &mut self,
        system: &str,
        user: &str,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<String, String> {
        self.called = true;
        self.system = system.to_string();
        self.user = user.to_string();
        for delta in self.deltas {
            on_delta(delta);
        }
        Ok(self.reply.to_string())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Script exhaustion surfaces as a readable error naming the call class, instead of a remove(0) panic.
    #[test]
    fn fake_router_exhaustion_names_the_wanted_call() {
        let mut router = FakeRouter::new(vec![Ok(tool_reply("count_mail", r#"{"since_days":7}"#))]);
        let first = router.call("p", None).unwrap();
        let err = router
            .call("p", Some((&first, missing_lang_instruction())))
            .unwrap_err();
        assert_eq!(
            err,
            "no scripted replies left: call #2 wanted a missing-lang corrective retry"
        );
    }
}
