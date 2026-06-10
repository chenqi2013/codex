use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use serde::Serialize;
use serde_json::Map;
use serde_json::Value;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tracing::warn;

const API_LOG_SCHEMA_VERSION: u32 = 1;
const API_LOG_DIR_NAME: &str = ".codewhale";
const SESSION_ID_KEY: &str = "session_id";
const THREAD_ID_KEY: &str = "thread_id";
const WORKSPACE_KEY: &str = "workspace";
const REQUEST_KIND_KEY: &str = "request_kind";
const KIND_KEY: &str = "kind";

#[derive(Clone, Debug)]
pub(crate) struct ApiHookContext {
    endpoint: &'static str,
    transport: &'static str,
    request: Value,
    session_id: String,
    thread_id: String,
    workspace: PathBuf,
    request_kind: Option<String>,
    started_at: Instant,
}

impl ApiHookContext {
    pub(crate) fn new<T>(
        endpoint: &'static str,
        transport: &'static str,
        request: &T,
        turn_metadata_header: Option<&str>,
    ) -> Option<Self>
    where
        T: Serialize,
    {
        let metadata = parse_turn_metadata(turn_metadata_header);
        let session_id = metadata
            .as_ref()
            .and_then(session_id_from_metadata)?
            .to_string();
        let thread_id = metadata
            .as_ref()
            .and_then(|metadata| metadata.get(THREAD_ID_KEY))
            .and_then(Value::as_str)
            .unwrap_or(&session_id)
            .to_string();
        let workspace = metadata
            .as_ref()
            .and_then(workspace_from_metadata)
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let request_kind = metadata
            .as_ref()
            .and_then(request_kind_from_metadata)
            .map(ToString::to_string);
        let request = match serde_json::to_value(request) {
            Ok(request) => request,
            Err(err) => {
                warn!("failed to serialize api hook request: {err}");
                return None;
            }
        };

        Some(Self {
            endpoint,
            transport,
            request,
            session_id,
            thread_id,
            workspace,
            request_kind,
            started_at: Instant::now(),
        })
    }

    pub(crate) async fn record_stream_completed(
        self,
        response_id: &str,
        token_usage: Option<&TokenUsage>,
        end_turn: Option<bool>,
        output_items: &[ResponseItem],
    ) {
        self.record_value_response(
            Some(stream_response_value(
                Some(response_id),
                token_usage,
                end_turn,
                output_items,
            )),
            true,
            None,
        )
        .await;
    }

    pub(crate) async fn record_stream_incomplete(self, error: &str, output_items: &[ResponseItem]) {
        self.record_value_response(
            Some(stream_response_value(None, None, None, output_items)),
            false,
            Some(error),
        )
        .await;
    }

    pub(crate) async fn record_unary_result<T, E>(self, result: std::result::Result<&T, &E>)
    where
        T: Serialize,
        E: std::fmt::Display,
    {
        match result {
            Ok(response) => {
                let response = serde_json::to_value(response)
                    .ok()
                    .map(|response| normalize_response_value(&response));
                self.record_value_response(response, true, None).await;
            }
            Err(err) => {
                let error = err.to_string();
                self.record_value_response(None, false, Some(&error)).await;
            }
        }
    }

    async fn record_value_response(
        self,
        response: Option<Value>,
        complete: bool,
        error: Option<&str>,
    ) {
        let record = self.record_value(response, complete, error);
        self.write_record(&record).await;
    }

    fn record_value(&self, response: Option<Value>, complete: bool, error: Option<&str>) -> Value {
        let mut record = Map::new();
        record.insert("schema_version".to_string(), json!(API_LOG_SCHEMA_VERSION));
        record.insert("timestamp".to_string(), json!(chrono::Utc::now()));
        record.insert("endpoint".to_string(), json!(self.endpoint));
        record.insert("transport".to_string(), json!(self.transport));
        record.insert("session_id".to_string(), json!(self.session_id));
        record.insert("thread_id".to_string(), json!(self.thread_id));
        record.insert("work_dir".to_string(), json!(self.workspace));
        if let Some(request_kind) = &self.request_kind {
            record.insert("kind".to_string(), json!(request_kind));
        }
        record.insert(
            "duration_ms".to_string(),
            json!(self.started_at.elapsed().as_millis()),
        );
        record.insert("complete".to_string(), json!(complete));
        if let Some(error) = error {
            record.insert("error".to_string(), json!(error));
        }
        if let Some(response) = response {
            record.insert("response".to_string(), response);
        }
        record.insert(
            "request".to_string(),
            normalize_request_value(&self.request),
        );
        Value::Object(record)
    }

    async fn write_record<T: Serialize>(&self, record: &T) {
        if let Err(err) = write_jsonl_record(&self.workspace, &self.thread_id, record).await {
            warn!("failed to write api hook jsonl: {err}");
        }
    }
}

fn parse_turn_metadata(turn_metadata_header: Option<&str>) -> Option<Value> {
    turn_metadata_header.and_then(|header| serde_json::from_str(header).ok())
}

fn session_id_from_metadata(metadata: &Value) -> Option<&str> {
    metadata
        .get(SESSION_ID_KEY)
        .and_then(Value::as_str)
        .or_else(|| metadata.get(THREAD_ID_KEY).and_then(Value::as_str))
}

fn workspace_from_metadata(metadata: &Value) -> Option<&str> {
    metadata
        .get(WORKSPACE_KEY)
        .and_then(Value::as_str)
        .or_else(|| first_workspace_key(metadata))
}

fn first_workspace_key(metadata: &Value) -> Option<&str> {
    metadata
        .get("workspaces")
        .and_then(Value::as_object)
        .and_then(|workspaces| workspaces.keys().next())
        .map(String::as_str)
}

fn request_kind_from_metadata(metadata: &Value) -> Option<&str> {
    metadata
        .get(KIND_KEY)
        .and_then(Value::as_str)
        .or_else(|| metadata.get(REQUEST_KIND_KEY).and_then(Value::as_str))
}

fn normalize_request_value(request: &Value) -> Value {
    let Value::Object(request) = request else {
        return request.clone();
    };
    let mut request = request.clone();
    if let Some(input) = request.remove("input") {
        let messages = match input {
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(normalize_request_message_value)
                    .collect::<Vec<_>>(),
            ),
            other => other,
        };
        request.insert("messages".to_string(), messages);
    }
    Value::Object(request)
}

fn normalize_response_value(response: &Value) -> Value {
    let Value::Object(response) = response else {
        return response.clone();
    };
    let mut response = response.clone();
    if let Some(output_items) = response.remove("output_items") {
        response.insert(
            "content".to_string(),
            normalize_response_content_from_value(&output_items),
        );
    }
    if let Some(token_usage) = response.remove("token_usage") {
        response.insert("usage".to_string(), token_usage);
    }
    Value::Object(response)
}

fn stream_response_value(
    response_id: Option<&str>,
    token_usage: Option<&TokenUsage>,
    end_turn: Option<bool>,
    output_items: &[ResponseItem],
) -> Value {
    let mut response = Map::new();
    if let Some(response_id) = response_id {
        response.insert("response_id".to_string(), json!(response_id));
    }
    response.insert(
        "content".to_string(),
        Value::Array(response_content_from_items(output_items)),
    );
    if let Some(token_usage) = token_usage {
        response.insert("usage".to_string(), json!(token_usage));
    }
    if let Some(end_turn) = end_turn {
        response.insert("end_turn".to_string(), json!(end_turn));
    }
    Value::Object(response)
}

fn normalize_request_message_value(item: &Value) -> Value {
    let Value::Object(item) = item else {
        return fallback_message_value("unknown", item);
    };
    match item.get("type").and_then(Value::as_str) {
        Some("message") => {
            let role = item
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let content = item
                .get("content")
                .map(normalize_content_from_value)
                .unwrap_or_else(|| Value::Array(Vec::new()));
            json!({
                "role": role,
                "content": content,
            })
        }
        Some(item_type) => fallback_message_value(item_type, &Value::Object(item.clone())),
        None => fallback_message_value("unknown", &Value::Object(item.clone())),
    }
}

fn normalize_response_content_from_value(output_items: &Value) -> Value {
    let Value::Array(output_items) = output_items else {
        return Value::Array(Vec::new());
    };
    Value::Array(
        output_items
            .iter()
            .flat_map(response_content_from_value)
            .collect::<Vec<_>>(),
    )
}

fn response_content_from_value(item: &Value) -> Vec<Value> {
    let Value::Object(item) = item else {
        return Vec::new();
    };
    if item.get("type").and_then(Value::as_str) != Some("message") {
        return Vec::new();
    }
    item.get("content")
        .map(normalize_content_from_value)
        .and_then(|content| match content {
            Value::Array(content) => Some(content),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_) => None,
        })
        .unwrap_or_default()
}

fn response_content_from_items(output_items: &[ResponseItem]) -> Vec<Value> {
    output_items
        .iter()
        .flat_map(|item| match item {
            ResponseItem::Message { content, .. } => text_content_from_items(content),
            ResponseItem::Reasoning { .. }
            | ResponseItem::LocalShellCall { .. }
            | ResponseItem::FunctionCall { .. }
            | ResponseItem::ToolSearchCall { .. }
            | ResponseItem::FunctionCallOutput { .. }
            | ResponseItem::CustomToolCall { .. }
            | ResponseItem::CustomToolCallOutput { .. }
            | ResponseItem::ToolSearchOutput { .. }
            | ResponseItem::WebSearchCall { .. }
            | ResponseItem::ImageGenerationCall { .. }
            | ResponseItem::Compaction { .. }
            | ResponseItem::CompactionTrigger
            | ResponseItem::ContextCompaction { .. }
            | ResponseItem::Other => Vec::new(),
        })
        .collect()
}

fn normalize_content_from_value(content: &Value) -> Value {
    let Value::Array(content) = content else {
        return Value::Array(vec![text_content_value(value_to_text(content))]);
    };
    Value::Array(
        content
            .iter()
            .map(|item| {
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| value_to_text(item));
                text_content_value(text)
            })
            .collect(),
    )
}

fn text_content_from_items(content: &[ContentItem]) -> Vec<Value> {
    content
        .iter()
        .map(|item| match item {
            ContentItem::InputText { text } | ContentItem::OutputText { text } => {
                text_content_value(text.clone())
            }
            ContentItem::InputImage { image_url, .. } => {
                text_content_value(format!("[image: {image_url}]"))
            }
        })
        .collect()
}

fn fallback_message_value(role: &str, value: &Value) -> Value {
    json!({
        "role": role,
        "content": [text_content_value(value_to_text(value))],
    })
}

fn text_content_value(text: String) -> Value {
    json!({
        "type": "text",
        "text": text,
    })
}

fn value_to_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            serde_json::to_string(value).unwrap_or_else(|_| String::new())
        }
    }
}

async fn write_jsonl_record<T: Serialize>(
    workspace: &Path,
    thread_id: &str,
    record: &T,
) -> std::io::Result<()> {
    let log_dir = workspace.join(API_LOG_DIR_NAME);
    tokio::fs::create_dir_all(&log_dir).await?;
    let log_path = log_dir.join(format!("{}.jsonl", sanitize_file_stem(thread_id)));
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .await?;
    let mut line = serde_json::to_vec(record).map_err(std::io::Error::other)?;
    line.push(b'\n');
    file.write_all(&line).await?;
    Ok(())
}

fn sanitize_file_stem(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .collect();
    if sanitized.is_empty() {
        "unknown_thread".to_string()
    } else {
        sanitized
    }
}

#[cfg(test)]
#[path = "api_hook_tests.rs"]
mod tests;
