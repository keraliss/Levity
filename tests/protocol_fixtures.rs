use levity::agents::protocol::{structural_record, summary};
use serde_json::Value;

#[test]
fn real_codex_handshake_is_a_successful_rpc_response() {
    let fixture = include_str!("fixtures/codex-initialize.jsonl");
    let events: Vec<Value> = fixture
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let response = events
        .iter()
        .find(|event| event["id"] == 1)
        .expect("initialize reply");
    assert!(response.get("result").is_some());
    assert!(response.get("error").is_none());
    assert_eq!(summary(response), "rpc-response");
    assert_eq!(&structural_record(response), response);
}
