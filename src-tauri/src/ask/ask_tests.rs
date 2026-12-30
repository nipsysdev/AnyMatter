use super::*;
use crate::ask::form::{Lang, Outcome};

/// Flag lifecycle: register arms nothing, cancel arms, retire forgets — a cancel racing
/// ahead of registration plants an armed flag the later registration inherits.
#[test]
fn ask_aborts_flag_cancel_and_tombstone_semantics() {
    let aborts = AskAborts::default();
    let flag = aborts.flag_for(7);
    assert!(!flag.load(Ordering::Relaxed));
    aborts.cancel(7);
    assert!(flag.load(Ordering::Relaxed));
    aborts.retire(7);
    aborts.cancel(8);
    assert!(
        aborts.flag_for(8).load(Ordering::Relaxed),
        "a pre-registration cancel plants an armed flag"
    );
}

#[test]
fn ask_event_serializes_to_the_frozen_wire_shape() {
    assert_eq!(
        serde_json::to_string(&AskEvent::Status {
            phase: AskPhase::SearchingMail,
            text: None
        })
        .unwrap(),
        r#"{"event":"status","data":{"phase":"searching_mail"}}"#
    );
    assert_eq!(
        serde_json::to_string(&AskEvent::Status {
            phase: AskPhase::SearchingMail,
            text: Some("Looking through what I know…".to_string())
        })
        .unwrap(),
        r#"{"event":"status","data":{"phase":"searching_mail","text":"Looking through what I know…"}}"#
    );
    assert_eq!(
        serde_json::to_string(&AskEvent::Delta {
            text: "hi".to_string()
        })
        .unwrap(),
        r#"{"event":"delta","data":{"text":"hi"}}"#
    );
    assert_eq!(
        serde_json::to_string(&AskEvent::Form {
            form: bare_form(Outcome::NoMatch, Lang::Fr)
        })
        .unwrap(),
        r#"{"event":"form","data":{"form":{"outcome":"no_match","lang":"fr","tool":null,"rows":[],"counts":null,"plainText":null,"notes":[],"droppedRows":0}}}"#
    );
    assert_eq!(
        serde_json::to_string(&AskEvent::Status {
            phase: AskPhase::Generating,
            text: None
        })
        .unwrap(),
        r#"{"event":"status","data":{"phase":"generating"}}"#
    );
    // Done is the only authoritative final reply — pin it hardest.
    assert_eq!(
        serde_json::to_string(&AskEvent::Done {
            text: "full answer".to_string()
        })
        .unwrap(),
        r#"{"event":"done","data":{"text":"full answer"}}"#
    );
    // Cancelled is terminal and carries no data.
    assert_eq!(
        serde_json::to_string(&AskEvent::Cancelled).unwrap(),
        r#"{"event":"cancelled"}"#
    );
}
