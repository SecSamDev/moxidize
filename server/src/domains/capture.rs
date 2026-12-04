//! Wire format of the traffic capture written by the proxy: one JSON object per
//! proxied exchange, appended as a line to a JSONL file.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CAPTURE_SCHEMA: &str = "moxidize.capture/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyKind {
    #[default]
    Empty,
    Json,
    Text,
    Binary,
}

/// What is stored about one direction (request or response) of an exchange.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureMessage {
    /// Header name (lowercase) to every value, in order. Secrets are redacted.
    pub headers: BTreeMap<String, Vec<String>>,
    pub content_type: Option<String>,
    pub content_encoding: Option<String>,
    /// Bytes as sent on the wire (possibly compressed).
    pub size_wire: usize,
    /// Bytes after decoding `content_encoding`.
    pub size_decoded: usize,
    /// SHA-256 of the wire bytes.
    pub sha256: String,
    pub body_kind: BodyKind,
    pub body_json: Option<Value>,
    pub body_text: Option<String>,
    /// The stored body is a prefix of the real one (it exceeded the capture limit).
    pub truncated: bool,
    /// Set when the content type claims JSON but the body does not parse.
    pub json_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    #[serde(flatten)]
    pub message: CaptureMessage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureResponse {
    pub status: u16,
    #[serde(flatten)]
    pub message: CaptureMessage,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureClient {
    pub peer: String,
    pub forwarded_for: Option<String>,
    pub user_agent: Option<String>,
    pub http_version: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureUpstream {
    pub url: String,
    /// Where the target came from: `agent_run`, `scenario` or `configured`.
    pub source: String,
}

/// Set when moxidize answered the request from a mock rule instead of an upstream.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureMock {
    pub rule: String,
    /// How many requests the rule had answered, this one included.
    pub hit: u64,
}

/// Set when `patch` rules edited the upstream reply before the client got it: `response`
/// is the edited reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturePatch {
    /// The rules that ran, oldest first.
    pub rules: Vec<String>,
}

/// How the request was matched to an agent and run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureAttribution {
    /// `script`, `session` or `ip`.
    pub method: String,
    pub run_id: Option<String>,
    pub agent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureError {
    /// `upstream_connect`, `upstream_timeout`, `body_too_large`, `unknown_client`,
    /// `ssrf_blocked`, `no_upstream`, `mock_no_match`, `mock_script_error` or
    /// `ambiguous_attribution`.
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RhaiOutcome {
    pub task_id: u32,
    pub action: String,
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRecord {
    pub schema: String,
    pub capture_id: String,
    pub seq: u64,
    pub ts_start: String,
    pub ts_end: String,
    pub duration_ms: f64,
    pub client: CaptureClient,
    /// Moxidize agent the client was attributed to, when known.
    pub moxidize_agent: Option<String>,
    pub run_id: Option<String>,
    /// Value of the header named by `MOXIDIZE_PROXY_CLIENT_ID_HEADER`, when set: the
    /// identity the application under test announces for itself.
    pub client_id: Option<String>,
    pub request: CaptureRequest,
    pub upstream: Option<CaptureUpstream>,
    /// What the client received. When the exchange failed this is moxidize's own
    /// answer and `error` says why.
    pub response: Option<CaptureResponse>,
    pub error: Option<CaptureError>,
    pub rhai: Vec<RhaiOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mock: Option<CaptureMock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patched: Option<CapturePatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<CaptureAttribution>,
    /// Paths of values that were replaced, e.g. `request.headers.x-api-key`.
    pub redactions: Vec<String>,
}

/// Written next to the capture file when the proxy shuts down.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CaptureSummary {
    pub schema: String,
    pub capture_id: String,
    pub started: String,
    pub ended: String,
    pub total: u64,
    pub errors: u64,
    pub write_errors: u64,
    /// Records not written because the writer's queue was full.
    #[serde(default)]
    pub dropped: u64,
    /// `"METHOD /path"` to count.
    pub by_endpoint: BTreeMap<String, u64>,
    /// Status code to count.
    pub by_status: BTreeMap<String, u64>,
}
