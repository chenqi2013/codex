use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use pretty_assertions::assert_eq;
use serde_json::Value;
use tempfile::TempDir;

use super::ApiHookContext;
use super::sanitize_file_stem;

#[tokio::test]
async fn api_hook_writes_jsonl_under_workspace_thread_file() {
    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    let metadata = serde_json::json!({
        "session_id": "session_123",
        "thread_id": "thr_123",
        "workspace": workspace,
        "request_kind": "turn",
    });
    let hook = ApiHookContext::new(
        "/responses",
        "responses_http",
        &serde_json::json!({"model": "gpt-test"}),
        Some(&metadata.to_string()),
    )
    .expect("hook context");

    hook.record_stream_incomplete("cancelled", &[]).await;

    let log_path = workspace.join(".codewhale").join("thr_123.jsonl");
    let contents = tokio::fs::read_to_string(log_path).await.expect("jsonl");
    let lines = contents.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 1);
    let record: Value = serde_json::from_str(lines[0]).expect("json");
    assert_eq!(record["session_id"].as_str(), Some("session_123"));
    assert_eq!(record["thread_id"].as_str(), Some("thr_123"));
    assert_eq!(record["kind"].as_str(), Some("turn"));
    assert_eq!(
        record["work_dir"].as_str(),
        Some(workspace.to_str().expect("utf-8 workspace path"))
    );
    assert_eq!(record["complete"].as_bool(), Some(false));
    assert_eq!(record["error"].as_str(), Some("cancelled"));
    assert_eq!(record["request"]["model"].as_str(), Some("gpt-test"));
}

#[tokio::test]
async fn api_hook_normalizes_messages_and_response_content() {
    let temp_dir = TempDir::new().expect("temp dir");
    let workspace = temp_dir.path().join("workspace");
    let metadata = serde_json::json!({
        "thread_id": "thr_456",
        "workspace": workspace,
        "request_kind": "turn_loop",
    });
    let request = serde_json::json!({
        "model": "gpt-test",
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "hello"}]
        }]
    });
    let hook = ApiHookContext::new(
        "/responses",
        "responses_http",
        &request,
        Some(&metadata.to_string()),
    )
    .expect("hook context");
    let usage = TokenUsage {
        input_tokens: 10,
        cached_input_tokens: 2,
        output_tokens: 3,
        reasoning_output_tokens: 1,
        total_tokens: 13,
    };
    let output_items = vec![ResponseItem::Message {
        id: Some("msg_1".to_string()),
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            text: "hi there".to_string(),
        }],
        phase: None,
    }];

    hook.record_stream_completed("resp_1", Some(&usage), Some(true), &output_items)
        .await;

    let log_path = workspace.join(".codewhale").join("thr_456.jsonl");
    let contents = tokio::fs::read_to_string(log_path).await.expect("jsonl");
    let record: Value = serde_json::from_str(contents.lines().next().expect("line")).expect("json");
    assert_eq!(record["session_id"].as_str(), Some("thr_456"));
    assert_eq!(record["thread_id"].as_str(), Some("thr_456"));
    assert_eq!(record["kind"].as_str(), Some("turn_loop"));
    assert_eq!(
        record["request"]["messages"][0]["role"].as_str(),
        Some("user")
    );
    assert_eq!(
        record["request"]["messages"][0]["content"],
        serde_json::json!([{"type": "text", "text": "hello"}])
    );
    assert!(record["request"].get("input").is_none());
    assert_eq!(
        record["response"]["content"],
        serde_json::json!([{"type": "text", "text": "hi there"}])
    );
    assert_eq!(record["response"]["usage"], serde_json::json!(usage));
    assert!(record["response"].get("output_items").is_none());
    assert!(record["response"].get("token_usage").is_none());
}

#[test]
fn api_hook_sanitizes_thread_file_stem() {
    assert_eq!(sanitize_file_stem("thr_123-abc"), "thr_123-abc");
    assert_eq!(sanitize_file_stem("../bad/thread"), "badthread");
    assert_eq!(sanitize_file_stem(""), "unknown_thread");
}
