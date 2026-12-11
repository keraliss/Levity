use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
pub enum AgentKind {
    Claude,
    Codex,
}

impl AgentKind {
    pub fn executable(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Claude => &[
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--verbose",
                "--permission-prompts",
                "host",
                "--permission-mode",
                "manual",
            ],
            Self::Codex => &["app-server", "--listen", "stdio://"],
        }
    }
}

pub fn claude_message(text: &str) -> Value {
    json!({"type":"user", "message":{"role":"user", "content":text}})
}

pub fn codex_initialize() -> Value {
    json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"levity","title":"Levity protocol spike","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":false}}})
}

/// Diagnostic summaries deliberately omit raw payloads and secrets.
pub fn summary(value: &Value) -> String {
    let kind = value
        .get("method")
        .or_else(|| value.get("type"))
        .and_then(Value::as_str);
    if let Some(kind) = kind {
        return kind.to_owned();
    }
    if value.get("error").is_some() {
        return "rpc-error".into();
    }
    if value.get("id").is_some() {
        return "rpc-response".into();
    }
    "unknown-message".into()
}

/// Record protocol structure, never free-form strings (tokens can appear anywhere).
pub fn structural_record(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let safe = matches!(key.as_str(), "type" | "method" | "role" | "subtype")
                        && value.as_str().is_some_and(|s| {
                            s.len() < 120
                                && s.chars()
                                    .all(|c| c.is_ascii_alphanumeric() || "_/-:.".contains(c))
                        });
                    (
                        key.clone(),
                        if safe {
                            value.clone()
                        } else {
                            structural_record(value)
                        },
                    )
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(structural_record).collect()),
        Value::String(_) => Value::String("<redacted>".into()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn records_structure_without_chat_or_credentials() {
        let value = json!({"type":"assistant","message":{"content":[{"type":"text","text":"secret token"}]},"OPENAI_API_KEY":"sk-secret"});
        let record = structural_record(&value).to_string();
        assert!(!record.contains("sk-secret"));
        assert!(!record.contains("secret token"));
        assert!(record.contains("assistant"));
    }
    #[test]
    fn unknown_events_survive() {
        assert_eq!(
            summary(&json!({"type":"future_event","new":true})),
            "future_event"
        );
        assert_eq!(summary(&json!({"future":true})), "unknown-message");
    }
}
