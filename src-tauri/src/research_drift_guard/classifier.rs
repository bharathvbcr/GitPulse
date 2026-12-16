//! Local/small-model Wink & silent-semantic-drift classifier over sliding
//! transcript windows.
//!
//! Talks to an OpenAI-compatible (`/v1/chat/completions`) or Ollama (`/api/chat`)
//! HTTP endpoint. By default, only loopback endpoints (`localhost`, `127.0.0.1`,
//! `::1`) are permitted; non-loopback endpoints are refused unless
//! `allow_remote_endpoint` (`WAYLODE_DRIFT_ALLOW_REMOTE=1`) is explicitly enabled.
//! Every network, timeout, HTTP, or JSON parse failure returns
//! [`ClassifierError::Unavailable`] so the supervisor degrades silently with
//! zero impact on active agent execution.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::window::SlidingWindow;
use super::{truncate_chars, validate_endpoint_url, DriftVerdict};

/// Output of one classifier evaluation over a [`SlidingWindow`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClassificationOutcome {
    pub verdict: DriftVerdict,
    pub confidence: f32,
    pub reason: String,
    pub suggested_nudge: Option<String>,
    pub latency_ms: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl ClassificationOutcome {
    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.completion_tokens)
    }
}

/// Non-fatal classifier error; callers must degrade silently and skip nudging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifierError {
    /// Endpoint is unconfigured, offline, timed out, or returned invalid output.
    Unavailable(String),
    /// Endpoint URL violated the loopback-only privacy guardrail.
    EndpointRefused(String),
}

impl std::fmt::Display for ClassifierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(msg) | Self::EndpointRefused(msg) => f.write_str(msg),
        }
    }
}

/// Pluggable classifier interface for live local models and deterministic tests.
pub trait DriftClassifier {
    fn classify(&self, window: &SlidingWindow) -> Result<ClassificationOutcome, ClassifierError>;
}

const SYSTEM_PROMPT: &str = "\
You are an asynchronous Wink course-correction supervisor for a coding agent. \
Given the initial user task summary and a sliding window of observable tool calls \
(session.edit, session.command, session.usage), classify whether the agent is \
on_track, specification_drift (solving the wrong subproblem or editing off-spec files), \
reasoning_problem (stuck in non-converging rework or misconception), or \
silent_semantic_drift (plausible non-erroring changes that diverge silently from the task). \
Respond ONLY with compact JSON: \
{\"verdict\":\"on_track|specification_drift|reasoning_problem|silent_semantic_drift\",\
\"confidence\":0.0,\"reason\":\"short reason\",\"nudge\":\"one concise course-correction sentence or null\"}.";

/// HTTP/1.1 client for local OpenAI-compatible (`/v1/chat/completions`) or
/// Ollama (`/api/chat`) small-model servers with strict timeouts and loopback
/// enforcement.
#[derive(Debug, Clone)]
pub struct HttpLoopbackClassifier {
    endpoint_url: String,
    model: String,
    timeout: Duration,
    allow_remote: bool,
}

impl HttpLoopbackClassifier {
    pub fn new(
        endpoint_url: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
        allow_remote: bool,
    ) -> Result<Self, ClassifierError> {
        let endpoint_url = endpoint_url.into();
        validate_endpoint_url(&endpoint_url, allow_remote)
            .map_err(ClassifierError::EndpointRefused)?;
        Ok(Self {
            endpoint_url,
            model: model.into(),
            timeout,
            allow_remote,
        })
    }

    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }
}

impl DriftClassifier for HttpLoopbackClassifier {
    fn classify(&self, window: &SlidingWindow) -> Result<ClassificationOutcome, ClassifierError> {
        let started = Instant::now();
        let parsed = validate_endpoint_url(&self.endpoint_url, self.allow_remote)
            .map_err(ClassifierError::EndpointRefused)?;
        if parsed.scheme() != "http" {
            return Err(ClassifierError::Unavailable(
                "HttpLoopbackClassifier only supports plain http:// local endpoints".into(),
            ));
        }

        let host = parsed
            .host_str()
            .ok_or_else(|| ClassifierError::Unavailable("missing host".into()))?;
        let port = parsed.port_or_known_default().unwrap_or(80);
        let path_and_query = match parsed.query() {
            Some(q) => format!("{}?{}", parsed.path(), q),
            None => parsed.path().to_string(),
        };

        let user_content = window.render_classifier_prompt();
        let payload = serde_json::json!({
            "model": self.model,
            "temperature": 0.0,
            "max_tokens": 160,
            "stream": false,
            "messages": [
                { "role": "system", "content": SYSTEM_PROMPT },
                { "role": "user", "content": user_content }
            ]
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|e| ClassifierError::Unavailable(format!("serialize request: {e}")))?;

        let addrs: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|e| ClassifierError::Unavailable(format!("resolve {host}:{port}: {e}")))?
            .collect();
        let addr = addrs
            .into_iter()
            .next()
            .ok_or_else(|| ClassifierError::Unavailable(format!("no address for {host}:{port}")))?;

        let mut stream = TcpStream::connect_timeout(&addr, self.timeout)
            .map_err(|e| ClassifierError::Unavailable(format!("connect {addr}: {e}")))?;
        let _ = stream.set_read_timeout(Some(self.timeout));
        let _ = stream.set_write_timeout(Some(self.timeout));

        let req = format!(
            "POST {path_and_query} HTTP/1.1\r\n\
             Host: {host}:{port}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(req.as_bytes())
            .and_then(|_| stream.write_all(&body))
            .map_err(|e| ClassifierError::Unavailable(format!("write request: {e}")))?;

        // Cap response read to 64 KiB so a misbehaving server cannot OOM us.
        let mut raw = Vec::with_capacity(4096);
        let mut limited = stream.take(64 * 1024);
        limited
            .read_to_end(&mut raw)
            .map_err(|e| ClassifierError::Unavailable(format!("read response: {e}")))?;

        let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        parse_http_response(&raw, latency_ms, &user_content)
    }
}

fn parse_http_response(
    raw: &[u8],
    latency_ms: u64,
    user_content: &str,
) -> Result<ClassificationOutcome, ClassifierError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ClassifierError::Unavailable("malformed HTTP response".into()))?;
    let header_str = std::str::from_utf8(&raw[..split])
        .map_err(|_| ClassifierError::Unavailable("non-UTF-8 HTTP headers".into()))?;
    let status_line = header_str.lines().next().unwrap_or_default();
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(ClassifierError::Unavailable(format!(
            "classifier HTTP status {status_code}"
        )));
    }

    let body_bytes = &raw[split + 4..];
    let is_chunked = header_str
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked");
    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };

    let envelope: serde_json::Value = serde_json::from_slice(&decoded)
        .map_err(|e| ClassifierError::Unavailable(format!("invalid JSON body: {e}")))?;

    // Extract assistant message content from OpenAI or Ollama response shapes.
    let content = envelope
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .or_else(|| {
            envelope
                .pointer("/message/content")
                .and_then(|v| v.as_str())
        })
        .ok_or_else(|| ClassifierError::Unavailable("missing assistant message content".into()))?;

    let prompt_tokens = envelope
        .pointer("/usage/prompt_tokens")
        .and_then(|v| v.as_u64())
        .or_else(|| envelope.get("prompt_eval_count").and_then(|v| v.as_u64()))
        .unwrap_or_else(|| estimate_tokens(SYSTEM_PROMPT) + estimate_tokens(user_content));
    let completion_tokens = envelope
        .pointer("/usage/completion_tokens")
        .and_then(|v| v.as_u64())
        .or_else(|| envelope.get("eval_count").and_then(|v| v.as_u64()))
        .unwrap_or_else(|| estimate_tokens(content));

    parse_model_json(content, latency_ms, prompt_tokens, completion_tokens)
}

#[derive(Deserialize)]
struct RawModelDecision {
    verdict: DriftVerdict,
    #[serde(default)]
    confidence: f32,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    nudge: Option<String>,
}

fn parse_model_json(
    content: &str,
    latency_ms: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
) -> Result<ClassificationOutcome, ClassifierError> {
    let trimmed = content.trim();
    let json_slice = extract_json_object(trimmed).ok_or_else(|| {
        ClassifierError::Unavailable("no JSON object in classifier output".into())
    })?;
    let parsed: RawModelDecision = serde_json::from_str(json_slice)
        .map_err(|e| ClassifierError::Unavailable(format!("parse classifier verdict JSON: {e}")))?;
    let confidence = if parsed.confidence.is_finite() {
        parsed.confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let suggested_nudge = parsed
        .nudge
        .map(|s| truncate_chars(s.trim(), 280))
        .filter(|s| !s.is_empty());

    Ok(ClassificationOutcome {
        verdict: parsed.verdict,
        confidence,
        reason: truncate_chars(parsed.reason.trim(), 180),
        suggested_nudge,
        latency_ms,
        prompt_tokens,
        completion_tokens,
    })
}

fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end >= start).then(|| &text[start..=end])
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, ClassifierError> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..pos])
            .map_err(|_| ClassifierError::Unavailable("invalid chunk header".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| ClassifierError::Unavailable("invalid chunk size".into()))?;
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return Err(ClassifierError::Unavailable("truncated chunk".into()));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

/// Rough 4-chars-per-token estimator used only when a local server omits `usage`.
pub(crate) fn estimate_tokens(text: &str) -> u64 {
    ((text.chars().count() as u64) + 3) / 4
}
