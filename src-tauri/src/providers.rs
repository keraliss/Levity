//! Model server clients: Ollama native `/api/chat` (NDJSON) and OpenAI-compatible
//! `/chat/completions` (SSE), both streaming, both with tool calling.

use crate::settings::{Provider, ProviderKind};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Parsed JSON arguments; a `Value::String` holds raw text that was not valid JSON.
    pub arguments: Value,
}

/// An attached image: base64 data without a `data:` prefix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub mime: String,
    pub data: std::sync::Arc<str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Provider-neutral history, converted to each wire format per request so a conversation can
/// switch provider mid-way. The system prompt is rebuilt each turn and is not stored.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    User {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        tool_call_id: String,
        name: String,
        content: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Chunk {
    Content(String),
    Thinking(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Completion {
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

pub fn new_call_id() -> String {
    format!("call_{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default()
}

fn unreachable(provider: &Provider) -> String {
    match provider.kind {
        ProviderKind::Ollama => format!(
            "Ollama is not running at {} — start it with `ollama serve`",
            provider.base()
        ),
        ProviderKind::Openai => format!(
            "{} is not reachable at {} — is the server running?",
            provider.name,
            provider.base()
        ),
        ProviderKind::Managed => format!(
            "llama-server is not reachable at {} — it may have crashed",
            provider.base()
        ),
    }
}

fn request_error(provider: &Provider, error: reqwest::Error) -> String {
    if error.is_connect() || error.is_timeout() {
        unreachable(provider)
    } else {
        format!("{}: {error}", provider.name)
    }
}

async fn check_status(
    provider: &Provider,
    response: reqwest::Response,
) -> Result<reqwest::Response, String> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    let message = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| error_message(&v))
        .unwrap_or_else(|| body.trim().chars().take(500).collect());
    Err(format!(
        "{} returned HTTP {}: {message}",
        provider.name,
        status.as_u16()
    ))
}

fn error_message(v: &Value) -> Option<String> {
    match v.get("error")? {
        Value::String(s) => Some(s.clone()),
        e => e
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some(e.to_string())),
    }
}

fn secure_key_destination(base: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base) else {
        return false;
    };
    url.scheme() == "https"
        || (url.scheme() == "http"
            && url.host_str().is_some_and(|host| {
                host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }))
}

#[test]
fn remote_keys_require_https() {
    assert!(secure_key_destination("https://example.org/v1"));
    assert!(secure_key_destination("http://127.0.0.1:11434"));
    assert!(secure_key_destination("http://[::1]:11434"));
    assert!(!secure_key_destination("http://localhost.example.org"));
    assert!(!secure_key_destination("http://example.org/v1"));
}

async fn authorized(
    provider: &Provider,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::RequestBuilder, String> {
    Ok(match crate::credentials::lookup(provider).await? {
        Some(key) if secure_key_destination(provider.base()) => request.bearer_auth(key),
        Some(_) => return Err("Use HTTPS to send a provider key outside this device.".into()),
        None => request,
    })
}

pub async fn list_models(
    client: &reqwest::Client,
    provider: &Provider,
) -> Result<Vec<String>, String> {
    let url = match provider.kind {
        ProviderKind::Ollama => format!("{}/api/tags", provider.base()),
        ProviderKind::Openai | ProviderKind::Managed => format!("{}/models", provider.base()),
    };
    let response = authorized(provider, client.get(url))
        .await?
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| request_error(provider, e))?;
    let body: Value = check_status(provider, response)
        .await?
        .json()
        .await
        .map_err(|e| format!("{}: unexpected model list: {e}", provider.name))?;
    let (list, key) = match provider.kind {
        ProviderKind::Ollama => (&body["models"], "name"),
        ProviderKind::Openai | ProviderKind::Managed => (&body["data"], "id"),
    };
    Ok(list
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|m| m[key].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

fn args_object(arguments: &Value) -> Value {
    match arguments {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!({})),
        v => v.clone(),
    }
}

fn args_string(arguments: &Value) -> String {
    match arguments {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// Per-request options shared by both wire formats.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RequestOptions {
    pub num_ctx: u32,
    pub think: bool,
}

pub fn ollama_body(
    model: &str,
    system: &str,
    messages: &[Message],
    tools: &[Value],
    options: RequestOptions,
) -> Value {
    let mut wire = vec![json!({"role": "system", "content": system})];
    for m in messages {
        wire.push(match m {
            Message::User { content, images } => {
                let mut v = json!({"role": "user", "content": content});
                if !images.is_empty() {
                    v["images"] = images.iter().map(|i| Value::String(i.data.to_string())).collect();
                }
                v
            }
            Message::Assistant {
                content,
                tool_calls,
            } => {
                let mut v = json!({"role": "assistant", "content": content});
                if !tool_calls.is_empty() {
                    v["tool_calls"] = tool_calls
                        .iter()
                        .map(|c| {
                            json!({"function": {"name": c.name, "arguments": args_object(&c.arguments)}})
                        })
                        .collect();
                }
                v
            }
            Message::Tool { name, content, .. } => {
                json!({"role": "tool", "content": content, "tool_name": name})
            }
        });
    }
    let mut body = json!({
        "model": model,
        "messages": wire,
        "stream": true,
        "options": {"num_ctx": options.num_ctx},
        "think": options.think,
    });
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }
    body
}

/// OpenAI-compatible body. `think` becomes `chat_template_kwargs.enable_thinking` (llama.cpp,
/// vLLM, LM Studio…) unless `template_kwargs` is false (api.openai.com rejects unknown fields).
pub fn openai_body(
    model: &str,
    system: &str,
    messages: &[Message],
    tools: &[Value],
    think: Option<bool>,
) -> Value {
    let mut wire = vec![json!({"role": "system", "content": system})];
    for m in messages {
        wire.push(match m {
            Message::User { content, images } if !images.is_empty() => {
                let mut parts = vec![json!({"type": "text", "text": content})];
                parts.extend(images.iter().map(|i| {
                    json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{}", i.mime, i.data)}})
                }));
                json!({"role": "user", "content": parts})
            }
            Message::User { content, .. } => json!({"role": "user", "content": content}),
            Message::Assistant {
                content,
                tool_calls,
            } => {
                let mut v = json!({"role": "assistant", "content": content});
                if !tool_calls.is_empty() {
                    if content.is_empty() {
                        v["content"] = Value::Null;
                    }
                    v["tool_calls"] = tool_calls
                        .iter()
                        .map(|c| {
                            json!({"id": c.id, "type": "function",
                                   "function": {"name": c.name, "arguments": args_string(&c.arguments)}})
                        })
                        .collect();
                }
                v
            }
            Message::Tool {
                tool_call_id,
                content,
                ..
            } => json!({"role": "tool", "tool_call_id": tool_call_id, "content": content}),
        });
    }
    let mut body = json!({
        "model": model,
        "messages": wire,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(think) = think {
        body["chat_template_kwargs"] = json!({"enable_thinking": think});
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools.to_vec());
    }
    body
}

/// Splits a byte stream into lines (LF or CRLF).
#[derive(Default)]
pub struct LineBuffer {
    buf: Vec<u8>,
}

impl LineBuffer {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            lines.push(text.trim_end_matches('\r').to_owned());
        }
        lines
    }
    pub fn finish(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        let text = String::from_utf8_lossy(&rest).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

/// Parses Ollama `/api/chat` NDJSON lines.
#[derive(Default)]
pub struct OllamaParser {
    completion: Completion,
    /// The final `done: true` line arrived.
    pub done: bool,
}

impl OllamaParser {
    pub fn feed_line(&mut self, line: &str) -> Result<Vec<Chunk>, String> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(Vec::new());
        }
        let v: Value =
            serde_json::from_str(line).map_err(|e| format!("Bad response from Ollama: {e}"))?;
        if let Some(error) = error_message(&v) {
            return Err(format!("Ollama: {error}"));
        }
        let mut chunks = Vec::new();
        let message = &v["message"];
        if let Some(t) = message["thinking"].as_str().filter(|t| !t.is_empty()) {
            chunks.push(Chunk::Thinking(t.to_owned()));
        }
        if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
            chunks.push(Chunk::Content(t.to_owned()));
        }
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let function = &call["function"];
            let arguments = match &function["arguments"] {
                Value::String(s) => serde_json::from_str(s).unwrap_or(Value::String(s.clone())),
                Value::Null => json!({}),
                v => v.clone(),
            };
            self.completion.tool_calls.push(ToolCall {
                id: call["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(new_call_id),
                name: function["name"].as_str().unwrap_or_default().to_owned(),
                arguments,
            });
        }
        if v["done"].as_bool() == Some(true) {
            self.done = true;
            self.completion.prompt_tokens = v["prompt_eval_count"].as_u64();
            self.completion.completion_tokens = v["eval_count"].as_u64();
        }
        Ok(chunks)
    }
    pub fn finish(self) -> Completion {
        self.completion
    }
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Parses OpenAI-compatible SSE lines, accumulating `tool_calls` deltas by index.
#[derive(Default)]
pub struct SseParser {
    calls: Vec<(u64, PartialCall)>,
    completion: Completion,
    /// `[DONE]` arrived.
    pub done: bool,
    /// A choice carried a `finish_reason`; some servers send that and no `[DONE]`.
    pub finished: bool,
}

impl SseParser {
    pub fn feed_line(&mut self, line: &str) -> Result<Vec<Chunk>, String> {
        let Some(data) = line.strip_prefix("data:") else {
            return Ok(Vec::new()); // comments, `event:`, blank separators
        };
        let data = data.trim();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if data == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }
        let v: Value =
            serde_json::from_str(data).map_err(|e| format!("Bad streaming response: {e}"))?;
        if let Some(error) = error_message(&v) {
            return Err(error);
        }
        if let Some(usage) = v.get("usage").filter(|u| u.is_object()) {
            self.completion.prompt_tokens = usage["prompt_tokens"].as_u64();
            self.completion.completion_tokens = usage["completion_tokens"].as_u64();
        }
        let mut chunks = Vec::new();
        for choice in v["choices"].as_array().into_iter().flatten() {
            if choice["finish_reason"].is_string() {
                self.finished = true;
            }
            let delta = &choice["delta"];
            for key in ["reasoning_content", "reasoning"] {
                if let Some(t) = delta[key].as_str().filter(|t| !t.is_empty()) {
                    chunks.push(Chunk::Thinking(t.to_owned()));
                    break;
                }
            }
            if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                chunks.push(Chunk::Content(t.to_owned()));
            }
            for (position, call) in delta["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let index = call["index"].as_u64().unwrap_or(position as u64);
                let slot = match self.calls.iter().position(|(i, _)| *i == index) {
                    Some(slot) => slot,
                    None => {
                        self.calls.push((index, PartialCall::default()));
                        self.calls.len() - 1
                    }
                };
                let partial = &mut self.calls[slot].1;
                if let Some(id) = call["id"].as_str().filter(|s| !s.is_empty()) {
                    partial.id = id.to_owned();
                }
                let function = &call["function"];
                if let Some(name) = function["name"].as_str() {
                    partial.name.push_str(name);
                }
                match &function["arguments"] {
                    Value::String(s) => partial.arguments.push_str(s),
                    Value::Null => {}
                    v => partial.arguments.push_str(&v.to_string()),
                }
            }
        }
        Ok(chunks)
    }

    pub fn finish(mut self) -> Completion {
        self.calls.sort_by_key(|(i, _)| *i);
        self.completion.tool_calls = self
            .calls
            .into_iter()
            .map(|(_, p)| {
                let raw = p.arguments.trim();
                let arguments = if raw.is_empty() {
                    json!({})
                } else {
                    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
                };
                ToolCall {
                    id: if p.id.is_empty() { new_call_id() } else { p.id },
                    name: p.name,
                    arguments,
                }
            })
            .collect();
        self.completion
    }
}

/// How long a stream may stay silent. Loading a model and reading a long prompt can take
/// minutes; once tokens flow, a long pause means the server is stuck.
#[derive(Clone, Copy)]
struct IdleTimeouts {
    first_token: Duration,
    between: Duration,
}

const IDLE_TIMEOUTS: IdleTimeouts = IdleTimeouts {
    first_token: Duration::from_secs(600),
    between: Duration::from_secs(120),
};

/// Streams one model call, forwarding text/reasoning chunks to `on_chunk`. A `Managed` provider
/// must carry the running `llama-server` base URL (`http://127.0.0.1:<port>/v1`).
#[allow(clippy::too_many_arguments)]
pub async fn stream_chat(
    client: &reqwest::Client,
    provider: &Provider,
    model: &str,
    system: &str,
    messages: &[Message],
    tools: &[Value],
    options: RequestOptions,
    on_chunk: &mut (dyn FnMut(Chunk) + Send),
) -> Result<Completion, String> {
    stream_chat_with(
        client,
        provider,
        model,
        system,
        messages,
        tools,
        options,
        on_chunk,
        IDLE_TIMEOUTS,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stream_chat_with(
    client: &reqwest::Client,
    provider: &Provider,
    model: &str,
    system: &str,
    messages: &[Message],
    tools: &[Value],
    options: RequestOptions,
    on_chunk: &mut (dyn FnMut(Chunk) + Send),
    idle: IdleTimeouts,
) -> Result<Completion, String> {
    let (url, body) = match provider.kind {
        ProviderKind::Ollama => (
            format!("{}/api/chat", provider.base()),
            ollama_body(model, system, messages, tools, options),
        ),
        ProviderKind::Openai | ProviderKind::Managed => (
            format!("{}/chat/completions", provider.base()),
            openai_body(
                model,
                system,
                messages,
                tools,
                provider.accepts_template_kwargs().then_some(options.think),
            ),
        ),
    };
    let silent = |limit: Duration| {
        format!(
            "{}: no response for {} s, giving up",
            provider.name,
            limit.as_secs()
        )
    };
    // Ollama holds a tool call back until it is complete, which for a large file write on a
    // slow model is a long silence in the middle of a healthy stream.
    let between = if provider.kind == ProviderKind::Ollama && !tools.is_empty() {
        idle.first_token
    } else {
        idle.between
    };
    let first_deadline = Instant::now() + idle.first_token;
    let send = authorized(provider, client.post(url))
        .await?
        .json(&body)
        .send();
    let response = timeout_at(first_deadline, send)
        .await
        .map_err(|_| silent(idle.first_token))?
        .map_err(|e| request_error(provider, e))?;
    let response = check_status(provider, response).await?;
    let mut stream = response.bytes_stream();
    let mut lines = LineBuffer::default();
    let mut ollama = OllamaParser::default();
    let mut sse = SseParser::default();
    let mut started = false;
    let mut feed = |line: &str,
                    ollama: &mut OllamaParser,
                    sse: &mut SseParser,
                    started: &mut bool|
     -> Result<(), String> {
        let chunks = match provider.kind {
            ProviderKind::Ollama => ollama.feed_line(line)?,
            ProviderKind::Openai | ProviderKind::Managed => sse.feed_line(line)?,
        };
        // A role-only opening delta is not a token.
        *started |=
            !chunks.is_empty() || !sse.calls.is_empty() || !ollama.completion.tool_calls.is_empty();
        chunks.into_iter().for_each(&mut *on_chunk);
        Ok(())
    };
    let complete = |ollama: &OllamaParser, sse: &SseParser| ollama.done || sse.done || sse.finished;
    let mut failure = None;
    // Stop at the end marker: a server may keep the connection open afterwards.
    while !(ollama.done || sse.done) {
        let (deadline, limit) = if started {
            (Instant::now() + between, between)
        } else {
            (first_deadline, idle.first_token)
        };
        let bytes = match timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(bytes))) => bytes,
            Ok(None) => break,
            Ok(Some(Err(e))) => {
                failure = Some(format!("{}: stream interrupted: {e}", provider.name));
                break;
            }
            Err(_) => {
                failure = Some(silent(limit));
                break;
            }
        };
        for line in lines.push(&bytes) {
            feed(&line, &mut ollama, &mut sse, &mut started)?;
        }
    }
    let early = || {
        format!(
            "{}: stream ended early, the answer is incomplete",
            provider.name
        )
    };
    if let Some(line) = lines.finish() {
        // An unterminated last line of a cut-off stream is usually half a JSON object.
        if let Err(e) = feed(&line, &mut ollama, &mut sse, &mut started)
            && !complete(&ollama, &sse)
        {
            return Err(
                if serde_json::from_str::<Value>(line.trim_start_matches("data:")).is_ok() {
                    e
                } else {
                    failure.unwrap_or_else(early)
                },
            );
        }
    }
    if !complete(&ollama, &sse) {
        return Err(failure.unwrap_or_else(early));
    }
    Ok(match provider.kind {
        ProviderKind::Ollama => ollama.finish(),
        ProviderKind::Openai | ProviderKind::Managed => sse.finish(),
    })
}

/// Splits `<think>…</think>` spans out of streamed content, even when tags straddle chunks.
#[derive(Default)]
pub struct ThinkSplitter {
    pending: String,
    inside: bool,
}

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

impl ThinkSplitter {
    pub fn feed(&mut self, text: &str) -> Vec<Chunk> {
        self.pending.push_str(text);
        let mut out = Vec::new();
        loop {
            let tag = if self.inside { CLOSE } else { OPEN };
            if let Some(pos) = self.pending.find(tag) {
                let before: String = self.pending.drain(..pos).collect();
                self.pending.drain(..tag.len());
                self.push(&mut out, before);
                self.inside = !self.inside;
                continue;
            }
            // Hold back a trailing prefix of the tag; emit the rest.
            let keep = (1..tag.len())
                .rev()
                .find(|&n| self.pending.ends_with(&tag[..n]))
                .unwrap_or(0);
            let emit: String = self.pending.drain(..self.pending.len() - keep).collect();
            self.push(&mut out, emit);
            break;
        }
        out
    }

    pub fn finish(&mut self) -> Vec<Chunk> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.pending);
        self.push(&mut out, rest);
        out
    }

    fn push(&self, out: &mut Vec<Chunk>, text: String) {
        if text.is_empty() {
            return;
        }
        let chunk = if self.inside {
            Chunk::Thinking(text)
        } else {
            Chunk::Content(text)
        };
        match (out.last_mut(), chunk) {
            (Some(Chunk::Content(a)), Chunk::Content(b)) => a.push_str(&b),
            (Some(Chunk::Thinking(a)), Chunk::Thinking(b)) => a.push_str(&b),
            (_, chunk) => out.push(chunk),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_accumulates_tool_call_deltas_by_index() {
        let stream = [
            r#"data: {"choices":[{"delta":{"role":"assistant","reasoning_content":"hmm"}}]}"#,
            "",
            r#"data: {"choices":[{"delta":{"content":"Let me look."}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read_","arguments":""}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"file","arguments":"{\"pa"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","function":{"name":"bash","arguments":"{\"command\":"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"ls\"}"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            ": keep-alive",
            r#"data: {"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":34}}"#,
            "data: [DONE]",
        ];
        let mut parser = SseParser::default();
        let mut chunks = Vec::new();
        for line in stream {
            chunks.extend(parser.feed_line(line).unwrap());
        }
        assert!(parser.done);
        assert_eq!(
            chunks,
            vec![
                Chunk::Thinking("hmm".into()),
                Chunk::Content("Let me look.".into())
            ]
        );
        let done = parser.finish();
        assert_eq!(done.prompt_tokens, Some(12));
        assert_eq!(done.completion_tokens, Some(34));
        assert_eq!(
            done.tool_calls,
            vec![
                ToolCall {
                    id: "call_a".into(),
                    name: "read_file".into(),
                    arguments: json!({"path": "a.rs"})
                },
                ToolCall {
                    id: "call_b".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"})
                },
            ]
        );
        let mut bad = SseParser::default();
        bad.feed_line(r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"x","arguments":"{oops"}}]}}]}"#).unwrap();
        let call = &bad.finish().tool_calls[0];
        assert_eq!(call.arguments, Value::String("{oops".into()));
        assert!(call.id.starts_with("call_"));
        assert!(
            SseParser::default()
                .feed_line(r#"data: {"error":{"message":"boom"}}"#)
                .is_err()
        );
    }

    #[test]
    fn ollama_ndjson_parsing() {
        let body = concat!(
            r#"{"model":"q","message":{"role":"assistant","content":"","thinking":"plan"},"done":false}"#,
            "\n",
            r#"{"model":"q","message":{"role":"assistant","content":"Hi "},"done":false}"#,
            "\r\n",
            r#"{"model":"q","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"glob","arguments":{"pattern":"*.rs"}}}]},"done":false}"#,
            "\n",
            r#"{"model":"q","message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":5,"eval_count":7}"#,
        );
        let mut lines = LineBuffer::default();
        let mut parser = OllamaParser::default();
        let mut chunks = Vec::new();
        // Feed in awkward byte-sized pieces to exercise line reassembly.
        for piece in body.as_bytes().chunks(7) {
            for line in lines.push(piece) {
                chunks.extend(parser.feed_line(&line).unwrap());
            }
        }
        if let Some(line) = lines.finish() {
            chunks.extend(parser.feed_line(&line).unwrap());
        }
        assert_eq!(
            chunks,
            vec![Chunk::Thinking("plan".into()), Chunk::Content("Hi ".into())]
        );
        let done = parser.finish();
        assert_eq!(done.prompt_tokens, Some(5));
        assert_eq!(done.completion_tokens, Some(7));
        assert_eq!(done.tool_calls.len(), 1);
        assert_eq!(done.tool_calls[0].name, "glob");
        assert_eq!(done.tool_calls[0].arguments, json!({"pattern": "*.rs"}));
        assert!(done.tool_calls[0].id.starts_with("call_"));
        let err = OllamaParser::default()
            .feed_line(r#"{"error":"model 'x' not found"}"#)
            .unwrap_err();
        assert!(err.contains("not found"));
    }

    #[test]
    fn think_tags_split_across_chunks() {
        let mut s = ThinkSplitter::default();
        let mut out = Vec::new();
        for piece in [
            "<thi",
            "nk>reason",
            "ing</th",
            "ink>Answer <b>",
            "ok</b> <",
            "t",
        ] {
            out.extend(s.feed(piece));
        }
        out.extend(s.finish());
        let thinking: String = out
            .iter()
            .filter_map(|c| match c {
                Chunk::Thinking(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let content: String = out
            .iter()
            .filter_map(|c| match c {
                Chunk::Content(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking, "reasoning");
        assert_eq!(content, "Answer <b>ok</b> <t");
        let mut plain = ThinkSplitter::default();
        assert_eq!(plain.feed("a < b"), vec![Chunk::Content("a < b".into())]);
    }

    #[test]
    fn wire_formats_carry_tool_results() {
        let history = vec![
            Message::User {
                content: "hi".into(),
                images: vec![Image {
                    mime: "image/png".into(),
                    data: "QUJD".into(),
                    name: Some("a.png".into()),
                }],
            },
            Message::Assistant {
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    arguments: json!({"command": "ls"}),
                }],
            },
            Message::Tool {
                tool_call_id: "c1".into(),
                name: "bash".into(),
                content: "out".into(),
            },
        ];
        let o = ollama_body(
            "m",
            "sys",
            &history,
            &[json!({})],
            RequestOptions {
                num_ctx: 4096,
                think: false,
            },
        );
        assert_eq!(o["options"]["num_ctx"], 4096);
        assert_eq!(o["think"], false);
        assert_eq!(o["messages"][1]["images"][0], "QUJD");
        assert_eq!(o["messages"][1]["content"], "hi");
        assert_eq!(o["stream"], true);
        assert_eq!(
            o["messages"][2]["tool_calls"][0]["function"]["arguments"]["command"],
            "ls"
        );
        assert_eq!(o["messages"][3]["tool_name"], "bash");
        let a = openai_body("m", "sys", &history, &[], Some(false));
        assert!(a.get("tools").is_none());
        assert_eq!(a["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(a["messages"][1]["content"][0]["text"], "hi");
        assert_eq!(
            a["messages"][1]["content"][1]["image_url"]["url"],
            "data:image/png;base64,QUJD"
        );
        assert!(
            openai_body("m", "s", &[], &[], None)
                .get("chat_template_kwargs")
                .is_none()
        );
        let user = serde_json::to_value(Message::User {
            content: "x".into(),
            images: vec![],
        })
        .unwrap();
        assert!(user.get("images").is_none());
        assert_eq!(a["messages"][2]["content"], Value::Null);
        assert_eq!(
            a["messages"][2]["tool_calls"][0]["function"]["arguments"],
            r#"{"command":"ls"}"#
        );
        assert_eq!(a["messages"][3]["tool_call_id"], "c1");
    }

    /// Answers one request with `parts` (pausing before each), then closes or holds the socket.
    async fn serve(parts: Vec<(u64, &'static str)>, hold: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0u8; 4096]).await;
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            for (pause, part) in parts {
                tokio::time::sleep(Duration::from_millis(pause)).await;
                let _ = socket.write_all(part.as_bytes()).await;
            }
            if hold {
                std::future::pending::<()>().await;
            }
        });
        base
    }

    async fn run(
        kind: ProviderKind,
        parts: Vec<(u64, &'static str)>,
        hold: bool,
    ) -> (Result<Completion, String>, String) {
        let provider = Provider {
            name: "Test".into(),
            kind,
            base_url: serve(parts, hold).await,
            ..Provider::default()
        };
        let idle = IdleTimeouts {
            first_token: Duration::from_millis(1500),
            between: Duration::from_millis(300),
        };
        let mut text = String::new();
        let result = stream_chat_with(
            &client(),
            &provider,
            "m",
            "s",
            &[],
            &[],
            RequestOptions::default(),
            &mut |chunk| {
                if let Chunk::Content(t) = chunk {
                    text.push_str(&t);
                }
            },
            idle,
        )
        .await;
        (result, text)
    }

    const ROLE: &str = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
    const HI: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n";
    const STOP: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
    const DONE: &str = "data: [DONE]\n\n";

    #[tokio::test]
    async fn a_stream_is_complete_only_with_an_end_marker() {
        use ProviderKind::{Ollama, Openai};
        for parts in [vec![(0, HI), (0, DONE)], vec![(0, HI), (0, STOP)]] {
            for hold in [false, true] {
                let (result, text) = run(Openai, parts.clone(), hold).await;
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(text, "Hi");
            }
        }
        for parts in [vec![(0, HI)], vec![(0, HI), (0, "data: {\"cho")], vec![]] {
            let (result, _) = run(Openai, parts, false).await;
            assert!(result.unwrap_err().contains("ended early"));
        }
        let line = "{\"message\":{\"content\":\"Hi\"},\"done\":false}\n";
        let (result, text) = run(Ollama, vec![(0, line)], false).await;
        assert!(result.unwrap_err().contains("ended early"));
        assert_eq!(text, "Hi");
        let last = "{\"message\":{\"content\":\"\"},\"done\":true}";
        let (result, _) = run(Ollama, vec![(0, line), (0, last)], false).await;
        assert!(result.is_ok(), "{result:?}");
    }

    #[tokio::test]
    async fn a_silent_stream_times_out_but_a_slow_first_token_does_not() {
        let slow_start = vec![(0, ROLE), (700, HI), (0, DONE)];
        let (result, text) = run(ProviderKind::Openai, slow_start, false).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(text, "Hi");
        let (result, _) = run(ProviderKind::Openai, vec![(0, HI)], true).await;
        assert!(result.unwrap_err().contains("no response"));
        let (result, _) = run(ProviderKind::Openai, vec![(0, ROLE)], true).await;
        assert!(result.unwrap_err().contains("no response"));
    }
}
