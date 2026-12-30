use super::*;
use crate::ask::test_support::{tool_reply, FakeRouter};

#[test]
fn empty_tool_calls_reply_retries_instead_of_unavailable() {
    // A recognizable assistant reply with no usable channel (null content, empty tool_calls)
    // is responded-but-useless: the corrective retry fires, never the unavailability
    // terminal.
    let mut router = FakeRouter::new(vec![
        Ok(CompletionOutcome {
            content: String::new(),
            finish_reason: Some("tool_calls".to_string()),
            tool_calls: None,
        }),
        Ok(tool_reply("count_mail", r#"{"since_days":7}"#)),
    ]);
    let outcome = route_question("how many this week?", &mut router);
    match outcome {
        RouteOutcome::Decided { provenance, .. } => assert_eq!(provenance, ROUTE_RETRIED),
        RouteOutcome::Unavailable => panic!("empty tool_calls must not read as unavailable"),
        RouteOutcome::Undecided => panic!("expected the retry to decide"),
    }
    assert_eq!(router.calls, 2);
}
