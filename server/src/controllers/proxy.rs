use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Instant,
};

use actix_web::{
    http::{header::HeaderMap, StatusCode},
    web::{self, Bytes, Data},
    HttpRequest, HttpResponse,
};
use futures_util::StreamExt;
use moxidize_core::api::agent::ConnectAgent;

use crate::{
    domains::capture::{
        CaptureAttribution, CaptureClient, CaptureError, CaptureMock, CapturePatch, CaptureRecord,
        CaptureRequest, CaptureResponse, CaptureUpstream, RhaiOutcome, CAPTURE_SCHEMA,
    },
    services::capture::{
        body::{describe_body, parse_json_body},
        now_rfc3339,
        redact::{redact_form, redact_headers, redact_json, scrub_headers, scrub_json, scrub_text},
    },
    services::expectations::ObservedExchange,
    services::mock::{MockDecision, MockMode, MockRequest, UpstreamReply},
    services::Attribution,
    state::{ProxyRuntime, ServerState},
    utils::now_milliseconds,
};

/// Headers that describe one TCP hop and must not be forwarded, plus
/// `content-length`, which is recomputed from the body actually sent.
const NOT_FORWARDED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

/// The target as a URL, when it is `http(s)://host[:port]` and nothing more; a bare
/// `host:port` gets a scheme. The host the guard judges is the one the URL parser
/// reads, so credentials, brackets or numeric spellings cannot hide another one.
fn parse_proxy_target(target: &str) -> Option<reqwest::Url> {
    let (base, _) = normalize_target(target, "https");
    let url = reqwest::Url::parse(&base).ok()?;
    (matches!(url.scheme(), "http" | "https") && crate::config::is_plain_target(&url))
        .then_some(url)
}

fn is_internal_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        // 0.0.0.0/8, "this network"
        || octets[0] == 0
        // 100.64.0.0/10, carrier-grade NAT
        || (octets[0] == 100 && (64..128).contains(&octets[1]))
}

fn is_internal_v6(ip: Ipv6Addr) -> bool {
    // An IPv4 address carried inside an IPv6 one (`::ffff:a.b.c.d`) is that address.
    if let Some(v4) = ip.to_ipv4() {
        return is_internal_v4(v4);
    }
    let s = ip.segments();
    // NAT64's well-known prefix `64:ff9b::/96` carries one in its last 32 bits.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return is_internal_v4(Ipv4Addr::new(a, b, c, d));
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // unique local fc00::/7 and link-local fe80::/10
        || (s[0] & 0xfe00) == 0xfc00
        || (s[0] & 0xffc0) == 0xfe80
}

/// A host the proxy must not reach on a scenario's say-so: loopback, private, link-local
/// and similar addresses, and `localhost`. A name that merely resolves to one is not
/// caught here (no lookup is made).
fn is_internal_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    match host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        Ok(IpAddr::V4(ip)) => is_internal_v4(ip),
        Ok(IpAddr::V6(ip)) => is_internal_v6(ip),
        Err(_) => {
            let host = host.to_ascii_lowercase();
            host == "localhost" || host.ends_with(".localhost")
        }
    }
}

/// A plain `http(s)://host[:port]` target whose host is not internal.
fn is_safe_proxy_target_inner(target: &str) -> bool {
    parse_proxy_target(target)
        .is_some_and(|url| url.host_str().is_some_and(|host| !is_internal_host(host)))
}

/// The `host:port` forms an allowlist entry can take for `url`: its port when it names
/// one, otherwise the bare host and the scheme's default port.
fn allowlist_names(url: &reqwest::Url) -> Vec<String> {
    let host = url.host_str().unwrap_or_default();
    match (url.port(), url.port_or_known_default()) {
        (Some(port), _) => vec![format!("{host}:{port}")],
        (None, Some(default)) => vec![host.to_string(), format!("{host}:{default}")],
        (None, None) => vec![host.to_string()],
    }
}

/// Whether the proxy may forward to `target`: it must be a plain `http(s)://host[:port]`
/// naming a host that is not internal, unless the operator listed exactly that host
/// and port in `MOXIDIZE_PROXY_ALLOWED_TARGETS`.
fn is_safe_proxy_target(target: &str, allowed: &[String]) -> bool {
    is_safe_proxy_target_inner(target)
        || parse_proxy_target(target).is_some_and(|url| {
            let names = allowlist_names(&url);
            allowed
                .iter()
                .any(|entry| names.iter().any(|name| entry.eq_ignore_ascii_case(name)))
        })
}

pub fn proxy_config(cfg: &mut web::ServiceConfig) {
    cfg.default_service(web::to(proxy_request));
}

/// What the client receives. Built either from the upstream response or by the
/// proxy itself when the exchange fails.
struct Reply {
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body: Bytes,
}

impl Reply {
    fn to_http(&self) -> HttpResponse {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::BAD_GATEWAY);
        let mut ret = HttpResponse::build(status);
        for (name, value) in &self.headers {
            if let Ok(v) = actix_web::http::header::HeaderValue::from_bytes(value) {
                ret.append_header((name.as_str(), v));
            }
        }
        ret.body(self.body.clone())
    }

    fn header_map(&self) -> BTreeMap<String, Vec<String>> {
        let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (n, v) in &self.headers {
            map.entry(n.to_ascii_lowercase())
                .or_default()
                .push(String::from_utf8_lossy(v).into_owned());
        }
        map
    }

    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
    }
}

fn header_multimap(headers: &HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (n, v) in headers.iter() {
        map.entry(n.as_str().to_ascii_lowercase())
            .or_default()
            .push(String::from_utf8_lossy(v.as_bytes()).into_owned());
    }
    map
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
}

/// Everything known about one exchange, filled in as it progresses and turned into a
/// capture record at the end.
struct Exchange {
    seq: u64,
    started: Instant,
    ts_start: String,
    start_ms: i64,
    client: CaptureClient,
    method: String,
    path: String,
    query: Option<String>,
    req_headers: BTreeMap<String, Vec<String>>,
    req_body: Bytes,
    moxidize_agent: Option<String>,
    run_id: Option<String>,
    upstream: Option<CaptureUpstream>,
    error: Option<CaptureError>,
    rhai: Vec<RhaiOutcome>,
    mock: Option<CaptureMock>,
    patched: Option<CapturePatch>,
    attribution: Option<CaptureAttribution>,
    /// The run an attribution script gave the request to, when one did.
    claimed_run: Option<String>,
}

impl Exchange {
    fn begin(req: &HttpRequest, rt: &ProxyRuntime) -> Self {
        let peer = req
            .connection_info()
            .peer_addr()
            .unwrap_or_default()
            .to_string();
        Self {
            seq: rt.next_seq(),
            started: Instant::now(),
            ts_start: now_rfc3339(),
            start_ms: now_milliseconds(),
            client: CaptureClient {
                peer,
                forwarded_for: header_text(req.headers(), "x-forwarded-for"),
                user_agent: header_text(req.headers(), "user-agent"),
                http_version: format!("{:?}", req.version()),
            },
            method: req.method().to_string(),
            path: req.path().to_string(),
            query: Some(req.query_string().to_string()).filter(|q| !q.is_empty()),
            req_headers: header_multimap(req.headers()),
            req_body: Bytes::new(),
            moxidize_agent: None,
            run_id: None,
            upstream: None,
            error: None,
            rhai: Vec::new(),
            mock: None,
            patched: None,
            attribution: None,
            claimed_run: None,
        }
    }

    /// The request as attribution scripts and mock rules see it.
    fn mock_request(&self) -> MockRequest {
        let ct = self.req_headers.get("content-type").and_then(|v| v.first());
        let ce = self
            .req_headers
            .get("content-encoding")
            .and_then(|v| v.first());
        MockRequest {
            method: self.method.clone(),
            path: self.path.clone(),
            query: self.query.clone(),
            headers: flat_headers(&self.req_headers),
            json: parse_json_body(
                ct.map(String::as_str),
                ce.map(String::as_str),
                &self.req_body,
            ),
        }
    }

    /// The exchange as expectations see it.
    fn observed(&self, reply: &Reply) -> ObservedExchange {
        let ct = self.req_headers.get("content-type").and_then(|v| v.first());
        let ce = self
            .req_headers
            .get("content-encoding")
            .and_then(|v| v.first());
        ObservedExchange {
            seq: self.seq,
            ts_ms: self.start_ms,
            method: self.method.clone(),
            path: self.path.clone(),
            query: self.query.clone(),
            request_headers: flat_headers(&self.req_headers),
            request_json: parse_json_body(
                ct.map(String::as_str),
                ce.map(String::as_str),
                &self.req_body,
            ),
            status: reply.status,
            response_headers: flat_headers(&reply.header_map()),
            response_json: parse_json_body(
                reply.header("content-type").as_deref(),
                reply.header("content-encoding").as_deref(),
                &reply.body,
            ),
            error: self
                .error
                .as_ref()
                .map(|e| format!("{}: {}", e.kind, e.message)),
            ..Default::default()
        }
    }

    /// An exchange that ends in a reply generated by the proxy, not the upstream.
    fn fail(&mut self, status: StatusCode, kind: &str, message: String) -> Reply {
        log::warn!(
            "Proxy {} {}: {} ({})",
            self.method,
            self.path,
            kind,
            message
        );
        self.error = Some(CaptureError {
            kind: kind.to_string(),
            message: message.clone(),
        });
        let body = serde_json::json!({ "error": message, "kind": kind }).to_string();
        Reply {
            status: status.as_u16(),
            headers: vec![
                ("content-type".into(), b"application/json".to_vec()),
                ("via".into(), b"1.1 moxidize".to_vec()),
            ],
            body: Bytes::from(body),
        }
    }

    fn finish(mut self, rt: &ProxyRuntime, reply: &Reply) {
        let per_run = match (&rt.evidence, &self.run_id, &self.moxidize_agent) {
            (Some(store), Some(run), Some(agent)) => {
                Some((store.clone(), run.clone(), agent.clone()))
            }
            _ => None,
        };
        if rt.capture.is_none() && per_run.is_none() {
            return;
        }
        let cfg = &rt.config;
        let mut redactions = Vec::new();
        let mut secrets: Vec<String> = Vec::new();

        let req_ct = self
            .req_headers
            .get("content-type")
            .and_then(|v| v.first().cloned());
        let req_ce = self
            .req_headers
            .get("content-encoding")
            .and_then(|v| v.first().cloned());
        let mut req_msg = describe_body(
            req_ct.as_deref(),
            req_ce.as_deref(),
            &self.req_body,
            cfg.capture_max_body_bytes,
        );
        req_msg.headers = self.req_headers.clone();
        redact_headers(
            &mut req_msg.headers,
            &cfg.redact_headers,
            "request.headers",
            &mut redactions,
            &mut secrets,
        );
        if let Some(j) = req_msg.body_json.as_mut() {
            redact_json(
                j,
                &cfg.redact_json_keys,
                "request.body_json",
                &mut redactions,
                &mut secrets,
            );
        }

        let mut resp_msg = describe_body(
            reply.header("content-type").as_deref(),
            reply.header("content-encoding").as_deref(),
            &reply.body,
            cfg.capture_max_body_bytes,
        );
        resp_msg.headers = reply.header_map();
        redact_headers(
            &mut resp_msg.headers,
            &cfg.redact_headers,
            "response.headers",
            &mut redactions,
            &mut secrets,
        );
        if let Some(j) = resp_msg.body_json.as_mut() {
            redact_json(
                j,
                &cfg.redact_json_keys,
                "response.body_json",
                &mut redactions,
                &mut secrets,
            );
        }

        if let Some(q) = self.query.as_mut() {
            *q = redact_form(
                q,
                &cfg.redact_json_keys,
                "request.query",
                &mut redactions,
                &mut secrets,
            );
        }
        if is_form(req_ct.as_deref()) {
            if let Some(t) = req_msg.body_text.as_mut() {
                *t = redact_form(
                    t,
                    &cfg.redact_json_keys,
                    "request.body_text",
                    &mut redactions,
                    &mut secrets,
                );
            }
        }
        if is_form(reply.header("content-type").as_deref()) {
            if let Some(t) = resp_msg.body_text.as_mut() {
                *t = redact_form(
                    t,
                    &cfg.redact_json_keys,
                    "response.body_text",
                    &mut redactions,
                    &mut secrets,
                );
            }
        }

        // Redacting by name only finds secrets where they are expected. Remember the
        // values found (for the whole run) and scrub them out of everything else too:
        // a secret echoed under another key, in a URL, or in a later exchange.
        let known = rt
            .known_secrets
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .learn(self.run_id.as_deref(), secrets);
        if !known.is_empty() {
            scrub_headers(
                &mut req_msg.headers,
                "request.headers",
                &known,
                &mut redactions,
            );
            scrub_headers(
                &mut resp_msg.headers,
                "response.headers",
                &known,
                &mut redactions,
            );
            for (msg, label) in [(&mut req_msg, "request"), (&mut resp_msg, "response")] {
                if let Some(j) = msg.body_json.as_mut() {
                    scrub_json(j, &format!("{label}.body_json"), &known, &mut redactions);
                }
                if let Some(t) = msg.body_text.as_mut() {
                    if let Some(clean) = scrub_text(t, &known) {
                        *t = clean;
                        redactions.push(format!("{label}.body_text"));
                    }
                }
            }
            if let Some(q) = self.query.as_mut() {
                if let Some(clean) = scrub_text(q, &known) {
                    *q = clean;
                    redactions.push("request.query".into());
                }
            }
            if let Some(clean) = scrub_text(&self.path, &known) {
                self.path = clean;
                redactions.push("request.path".into());
            }
            if let Some(e) = self.error.as_mut() {
                if let Some(clean) = scrub_text(&e.message, &known) {
                    e.message = clean;
                    redactions.push("error.message".into());
                }
            }
            if let Some(u) = self.upstream.as_mut() {
                if let Some(clean) = scrub_text(&u.url, &known) {
                    u.url = clean;
                    redactions.push("upstream.url".into());
                }
            }
        }

        let client_id = cfg
            .client_id_header
            .as_ref()
            .and_then(|h| self.req_headers.get(h))
            .and_then(|v| v.first().cloned());
        let record = CaptureRecord {
            schema: CAPTURE_SCHEMA.to_string(),
            capture_id: rt
                .capture
                .as_ref()
                .map(|s| s.capture_id().to_string())
                .unwrap_or_else(|| "per-run".to_string()),
            seq: self.seq,
            ts_start: self.ts_start,
            ts_end: now_rfc3339(),
            duration_ms: self.started.elapsed().as_secs_f64() * 1000.0,
            client: self.client,
            moxidize_agent: self.moxidize_agent,
            run_id: self.run_id.clone(),
            client_id,
            request: CaptureRequest {
                method: self.method,
                path: self.path,
                query: self.query,
                message: req_msg,
            },
            upstream: self.upstream,
            response: Some(CaptureResponse {
                status: reply.status,
                message: resp_msg,
            }),
            error: self.error,
            rhai: self.rhai,
            mock: self.mock,
            patched: self.patched,
            attribution: self.attribution,
            redactions,
        };
        if let Some((store, run, agent)) = per_run {
            match serde_json::to_vec(&record) {
                Ok(line) => {
                    if let Err(e) = store.append_traffic(&run, &agent, &line) {
                        log::error!("cannot write traffic for run {run}: {e}");
                    }
                }
                Err(e) => log::error!("cannot serialize traffic record: {e}"),
            }
        }
        if let Some(sink) = &rt.capture {
            sink.record(record);
        }
    }
}

enum BodyError {
    TooLarge,
    Read(String),
}

async fn read_body(mut stream: web::Payload, max: usize) -> Result<Bytes, BodyError> {
    let mut buf = web::BytesMut::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| BodyError::Read(e.to_string()))?;
        if buf.len() + chunk.len() > max {
            return Err(BodyError::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf.freeze())
}

/// `scheme://authority` for a target written either as a full URL or as a bare
/// `host:port`; a bare target uses `default_scheme`. Returns `(base, authority)`.
fn normalize_target(raw: &str, default_scheme: &str) -> (String, String) {
    let raw = raw.trim();
    // The scheme comes off before the trailing `/` does: trimming first would turn a
    // bare `http://` into the host name `http:`.
    for scheme in ["http://", "https://"] {
        if let Some(rest) = raw.strip_prefix(scheme) {
            let authority = rest.trim_end_matches('/');
            return (format!("{scheme}{authority}"), authority.to_string());
        }
    }
    let authority = raw.trim_end_matches('/');
    (
        format!("{default_scheme}://{authority}"),
        authority.to_string(),
    )
}

/// Picks the upstream for this request. Returns `(base_url, authority, source)`.
/// An attributed client uses its own run's target; an unattributed one can only use
/// the configured upstream (or, last, the global scenario target).
fn resolve_upstream(
    state: &ServerState,
    agent: Option<&ConnectAgent>,
    default_scheme: &str,
) -> Option<(String, String, &'static str)> {
    let cfg = &state.proxy.config;
    let per_agent = agent
        .and_then(|a| state.services.remote_server_for_agent(&a.id).ok())
        .filter(|s| !s.is_empty());
    let configured = cfg.upstream.clone();
    let global = state
        .services
        .remote_server()
        .ok()
        .filter(|s| !s.is_empty());
    let (raw, source) = match (agent.is_some(), per_agent, configured, global) {
        (true, Some(t), _, _) => (t, "agent_run"),
        (_, _, Some(t), _) => (t, "configured"),
        (_, _, None, Some(t)) => (t, "scenario"),
        _ => return None,
    };
    let (base, authority) = normalize_target(&raw, default_scheme);
    Some((base, authority, source))
}

fn is_form(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|c| {
        c.trim_start()
            .to_ascii_lowercase()
            .starts_with("application/x-www-form-urlencoded")
    })
}

fn flat_headers(map: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, String> {
    map.iter().map(|(k, v)| (k.clone(), v.join(", "))).collect()
}

async fn proxy_request(
    req: HttpRequest,
    stream: web::Payload,
    state: Data<ServerState>,
) -> HttpResponse {
    let mut ex = Exchange::begin(&req, &state.proxy);
    let reply = forward(&req, stream, &state, &mut ex).await;
    // Report the exchange so the agent's open expectations can be checked against it.
    // Unattributed traffic has no run, so there is nothing to check.
    if let Some(agent_id) = ex.moxidize_agent.clone() {
        ex.run_id = ex
            .claimed_run
            .clone()
            .or_else(|| state.services.run_for_agent(&agent_id));
        let resolved = state
            .services
            .observe_exchange(&agent_id, ex.observed(&reply));
        if !resolved.is_empty() {
            // An expectation may have opened the next phase: wake idle agents.
            crate::actors::agent::push_to_idle_agents(state.as_ref());
        }
        ex.rhai = resolved
            .into_iter()
            .map(|r| RhaiOutcome {
                task_id: r.task_id,
                action: r.action,
                ok: r.ok,
                error: r.error,
            })
            .collect();
    }
    let response = reply.to_http();
    ex.finish(&state.proxy, &reply);
    response
}

/// The status and error kind a failed upstream call is reported with.
fn classify_reqwest_error(e: &reqwest::Error) -> (StatusCode, &'static str) {
    if e.is_timeout() {
        (StatusCode::GATEWAY_TIMEOUT, "upstream_timeout")
    } else {
        (StatusCode::BAD_GATEWAY, "upstream_connect")
    }
}

async fn forward(
    req: &HttpRequest,
    stream: web::Payload,
    state: &ServerState,
    ex: &mut Exchange,
) -> Reply {
    let cfg = state.proxy.config.clone();

    if let Some(n) = req
        .headers()
        .get(actix_web::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
    {
        if n > cfg.max_body_bytes {
            return ex.fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                format!(
                    "request body of {n} bytes exceeds the {} byte limit",
                    cfg.max_body_bytes
                ),
            );
        }
    }

    // The body is read first: attribution scripts and mock rules look at it.
    let body = match read_body(stream, cfg.max_body_bytes).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => {
            return ex.fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
                format!("request body exceeds the {} byte limit", cfg.max_body_bytes),
            )
        }
        Err(BodyError::Read(e)) => {
            return ex.fail(
                StatusCode::BAD_REQUEST,
                "upstream_connect",
                format!("cannot read request body: {e}"),
            )
        }
    };
    ex.req_body = body.clone();
    let mock_req = ex.mock_request();

    let agent = match attribute(req, state, ex, &mock_req) {
        Ok(agent) => agent,
        Err(reply) => return reply,
    };
    ex.moxidize_agent = agent.as_ref().map(|a| a.id.clone());

    if let Some(a) = &agent {
        if let Some(reply) = try_mock(state, ex, a, &mock_req).await {
            return reply;
        }
    }

    let url = match pick_upstream(req, state, agent.as_ref(), ex) {
        Ok(url) => url,
        Err(reply) => return reply,
    };
    let reply = send_upstream(req, state, ex, &url, body).await;
    match &agent {
        Some(a) if ex.error.is_none() => patch_upstream_reply(state, ex, a, &mock_req, reply),
        _ => reply,
    }
}

/// Lets the run's `patch` rules edit the upstream reply (JSON or text, decoded first)
/// before the client gets it. A reply that cannot be decoded goes through untouched; a
/// rule that fails answers `500 mock_script_error` so the run cannot pass on a reply
/// the scenario meant to change and did not.
fn patch_upstream_reply(
    state: &ServerState,
    ex: &mut Exchange,
    agent: &ConnectAgent,
    mock_req: &MockRequest,
    reply: Reply,
) -> Reply {
    let encoding = reply
        .headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-encoding"))
        .map(|(_, v)| String::from_utf8_lossy(v).trim().to_ascii_lowercase());
    let body =
        match crate::services::capture::body::decode_content(encoding.as_deref(), &reply.body) {
            Ok(b) => b,
            Err(e) => {
                log::debug!("patch rules skipped for {} {}: {e}", ex.method, ex.path);
                return reply;
            }
        };
    let upstream = UpstreamReply {
        status: reply.status,
        headers: reply
            .headers
            .iter()
            .map(|(n, v)| {
                (
                    n.to_ascii_lowercase(),
                    String::from_utf8_lossy(v).into_owned(),
                )
            })
            .collect(),
        body,
    };
    match state
        .services
        .mock_patch(&agent.id, ex.claimed_run.as_deref(), mock_req, &upstream)
    {
        None => reply,
        Some(Ok((rules, edited))) => {
            let mut headers: Vec<(String, Vec<u8>)> = edited
                .headers
                .into_iter()
                .filter(|(n, _)| n != "content-encoding" && n != "content-length")
                .map(|(n, v)| (n, v.into_bytes()))
                .collect();
            headers.push(("x-moxidize-patched".into(), rules.join(",").into_bytes()));
            ex.patched = Some(CapturePatch { rules });
            Reply {
                status: edited.status,
                headers,
                body: Bytes::from(edited.body),
            }
        }
        Some(Err(failure)) => {
            ex.patched = Some(CapturePatch {
                rules: vec![failure.rule.clone()],
            });
            ex.fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mock_script_error",
                format!("patch rule '{}': {}", failure.rule, failure.message),
            )
        }
    }
}

/// Attributes the request to a moxidize agent: first by the runs' attribution scripts,
/// else by source address. X-Forwarded-For is only believed when the operator says
/// there is a trusted proxy in front. `Ok(None)` is an unknown client the operator
/// allows; the `Err` is the reply that refuses the request.
fn attribute(
    req: &HttpRequest,
    state: &ServerState,
    ex: &mut Exchange,
    mock_req: &MockRequest,
) -> Result<Option<ConnectAgent>, Reply> {
    let cfg = &state.proxy.config;
    let agent_ip = match (&ex.client.forwarded_for, cfg.trust_xff) {
        (Some(f), true) => f.split(',').next().unwrap_or("").trim().to_string(),
        _ => ex.client.peer.clone(),
    };
    log::debug!(
        "Proxy request: {} {} (client ip={})",
        ex.method,
        req.path(),
        agent_ip
    );
    match state.services.attribute_request(&agent_ip, mock_req) {
        Attribution::Claimed {
            agent,
            run_id,
            method,
        } => {
            ex.attribution = Some(CaptureAttribution {
                method: method.to_string(),
                run_id: Some(run_id.clone()),
                agent: agent.id.clone(),
            });
            ex.claimed_run = Some(run_id);
            Ok(Some(agent))
        }
        Attribution::Ambiguous(runs) => Err(ex.fail(
            StatusCode::CONFLICT,
            "ambiguous_attribution",
            format!(
                "the attribution scripts of runs {} all claim this request",
                runs.join(", ")
            ),
        )),
        Attribution::Unclaimed => match state.services.agent_from_ip(&agent_ip) {
            Ok(a) => {
                let runs = state.services.mock_runs_for_agent(&a.id);
                if runs.len() > 1 {
                    return Err(ex.fail(
                        StatusCode::CONFLICT,
                        "ambiguous_attribution",
                        format!(
                            "agent {} is in several mocking runs ({}) and no attribution script decided",
                            a.id,
                            runs.join(", ")
                        ),
                    ));
                }
                ex.attribution = Some(CaptureAttribution {
                    method: "ip".into(),
                    run_id: None,
                    agent: a.id.clone(),
                });
                Ok(Some(a))
            }
            Err(_) if cfg.allow_unknown_clients => Ok(None),
            Err(_) => {
                log::warn!("Proxy request from unknown IP {}", agent_ip);
                Err(ex.fail(
                    StatusCode::UNAUTHORIZED,
                    "unknown_client",
                    format!("no agent is registered from {agent_ip}"),
                ))
            }
        },
    }
}

/// A run that mocks answers the request itself; nothing reaches an upstream. `None`
/// means no rule took it and the request is forwarded.
async fn try_mock(
    state: &ServerState,
    ex: &mut Exchange,
    agent: &ConnectAgent,
    mock_req: &MockRequest,
) -> Option<Reply> {
    match state
        .services
        .mock_decision(&agent.id, ex.claimed_run.as_deref(), mock_req)
    {
        Some((_, MockDecision::Reply(m))) => {
            if !m.delay.is_zero() {
                actix_web::rt::time::sleep(m.delay).await;
            }
            ex.mock = Some(CaptureMock {
                rule: m.rule.clone(),
                hit: m.hit,
            });
            let mut headers: Vec<(String, Vec<u8>)> = m
                .headers
                .into_iter()
                .map(|(n, v)| (n, v.into_bytes()))
                .collect();
            headers.push(("via".into(), b"1.1 moxidize".to_vec()));
            headers.push(("x-moxidize-mock".into(), m.rule.into_bytes()));
            Some(Reply {
                status: m.status,
                headers,
                body: Bytes::from(m.body),
            })
        }
        Some((_, MockDecision::Failed { rule, message })) => {
            ex.mock = Some(CaptureMock {
                rule: rule.clone(),
                hit: 0,
            });
            Some(ex.fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mock_script_error",
                format!("mock rule '{rule}': {message}"),
            ))
        }
        Some((MockMode::Only, MockDecision::NoMatch)) => Some(ex.fail(
            StatusCode::NOT_IMPLEMENTED,
            "mock_no_match",
            format!("no mock rule answers {} {}", ex.method, ex.path),
        )),
        _ => None,
    }
}

/// The full upstream URL for the request, recorded on the exchange. The SSRF guard
/// applies here: the operator-set upstream is trusted, scenario-supplied targets are not.
fn pick_upstream(
    req: &HttpRequest,
    state: &ServerState,
    agent: Option<&ConnectAgent>,
    ex: &mut Exchange,
) -> Result<String, Reply> {
    let cfg = &state.proxy.config;
    let default_scheme = req.uri().scheme_str().unwrap_or("https").to_string();
    let Some((base, authority, source)) = resolve_upstream(state, agent, &default_scheme) else {
        return Err(ex.fail(
            StatusCode::BAD_GATEWAY,
            "no_upstream",
            "no remote server is configured for this request".into(),
        ));
    };
    let configured_authority = cfg
        .upstream
        .as_deref()
        .map(|u| normalize_target(u, "https").1);
    let trusted =
        source == "configured" && configured_authority.as_deref() == Some(authority.as_str());
    if !trusted && !is_safe_proxy_target(&base, &cfg.allowed_targets) {
        log::error!(
            "Proxy SSRF guard: refusing to forward to unsafe target '{}'",
            authority
        );
        return Err(ex.fail(
            StatusCode::BAD_GATEWAY,
            "ssrf_blocked",
            format!("target '{authority}' is not allowed"),
        ));
    }
    let url = format!(
        "{}{}",
        base,
        req.uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/")
    );
    ex.upstream = Some(CaptureUpstream {
        url: url.clone(),
        source: source.to_string(),
    });
    Ok(url)
}

/// Sends the request to `url` and reads the answer, within the body size limit.
async fn send_upstream(
    req: &HttpRequest,
    state: &ServerState,
    ex: &mut Exchange,
    url: &str,
    body: Bytes,
) -> Reply {
    let cfg = &state.proxy.config;
    let method = match reqwest::Method::from_bytes(req.method().as_str().as_bytes()) {
        Ok(m) => m,
        Err(e) => {
            return ex.fail(
                StatusCode::BAD_REQUEST,
                "invalid_method",
                format!("unsupported request method '{}': {e}", req.method()),
            )
        }
    };
    let mut builder = state.proxy.client.request(method, url);
    for (name, value) in req.headers().iter() {
        let n = name.as_str();
        if NOT_FORWARDED.contains(&n) || (n == "host" && !cfg.preserve_host) {
            continue;
        }
        builder = builder.header(n, value.as_bytes());
    }
    let mut response = match builder.body(body.to_vec()).send().await {
        Ok(v) => v,
        Err(e) => {
            let (status, kind) = classify_reqwest_error(&e);
            return ex.fail(status, kind, e.without_url().to_string());
        }
    };

    let status = response.status();
    log::debug!(
        "Proxy response: {} {} → {}",
        ex.method,
        req.path(),
        status.as_u16()
    );
    let mut headers: Vec<(String, Vec<u8>)> = Vec::new();
    for (n, v) in response.headers().iter() {
        if NOT_FORWARDED.contains(&n.as_str()) {
            continue;
        }
        headers.push((n.as_str().to_string(), v.as_bytes().to_vec()));
    }
    headers.push(("via".into(), b"1.1 moxidize".to_vec()));
    if response
        .content_length()
        .is_some_and(|n| n > cfg.max_body_bytes as u64)
    {
        return ex.fail(
            StatusCode::BAD_GATEWAY,
            "body_too_large",
            format!(
                "the upstream response exceeds the {} byte limit",
                cfg.max_body_bytes
            ),
        );
    }
    // Read chunk by chunk so a response without a length cannot fill the memory.
    let mut collected = web::BytesMut::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if collected.len() + chunk.len() > cfg.max_body_bytes {
                    return ex.fail(
                        StatusCode::BAD_GATEWAY,
                        "body_too_large",
                        format!(
                            "the upstream response exceeds the {} byte limit",
                            cfg.max_body_bytes
                        ),
                    );
                }
                collected.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(e) => {
                let (status, kind) = classify_reqwest_error(&e);
                return ex.fail(
                    status,
                    kind,
                    format!("reading the upstream response failed: {}", e.without_url()),
                );
            }
        }
    }

    Reply {
        status: status.as_u16(),
        headers,
        body: collected.freeze(),
    }
}

#[cfg(test)]
mod ssrf_tests {
    use super::{is_safe_proxy_target, is_safe_proxy_target_inner};

    #[test]
    fn localhost_is_unsafe() {
        assert!(!is_safe_proxy_target_inner("localhost"));
        assert!(!is_safe_proxy_target_inner("localhost:8080"));
        assert!(!is_safe_proxy_target_inner("foo.localhost"));
    }

    #[test]
    fn loopback_ip_is_unsafe() {
        assert!(!is_safe_proxy_target_inner("127.0.0.1"));
        assert!(!is_safe_proxy_target_inner("127.0.0.1:9000"));
    }

    #[test]
    fn unspecified_ip_is_unsafe() {
        assert!(!is_safe_proxy_target_inner("0.0.0.0"));
    }

    #[test]
    fn rfc1918_addresses_are_unsafe() {
        assert!(!is_safe_proxy_target_inner("10.0.0.1"));
        assert!(!is_safe_proxy_target_inner("172.16.0.1"));
        assert!(!is_safe_proxy_target_inner("172.20.0.1"));
        assert!(!is_safe_proxy_target_inner("172.31.255.255"));
        assert!(!is_safe_proxy_target_inner("192.168.1.1"));
    }

    #[test]
    fn rfc1918_boundaries_are_safe() {
        assert!(is_safe_proxy_target_inner("172.15.0.1"));
        assert!(is_safe_proxy_target_inner("172.32.0.1"));
    }

    #[test]
    fn link_local_is_unsafe() {
        assert!(!is_safe_proxy_target_inner("169.254.0.1"));
        assert!(!is_safe_proxy_target_inner("169.254.169.254"));
    }

    #[test]
    fn public_addresses_are_safe() {
        assert!(is_safe_proxy_target_inner("8.8.8.8"));
        assert!(is_safe_proxy_target_inner("8.8.8.8:443"));
        assert!(is_safe_proxy_target_inner("example.com"));
    }

    #[test]
    fn empty_authority_is_unsafe() {
        assert!(!is_safe_proxy_target_inner(""));
        assert!(!is_safe_proxy_target_inner(":8080"));
    }

    #[test]
    fn should_reject_loopback_and_private_targets_in_all_forms() {
        for target in [
            // a path, userinfo or brackets must not hide the host
            "http://127.0.0.1/api",
            "https://10.0.0.1/",
            "http://x@169.254.169.254",
            "http://user:pw@example.com",
            "http://[::1]:8080",
            // numeric spellings of 127.0.0.1
            "http://2130706433/",
            "http://127.1/",
            "http://0x7f.0.0.1",
            // other internal IPv4 ranges
            "http://100.64.0.1",
            "http://100.127.255.255",
            "http://0.1.2.3",
            "http://255.255.255.255",
            "http://224.0.0.1",
            // internal IPv6, directly and through an embedded IPv4
            "http://[fd00::1]",
            "http://[fe80::1]",
            "http://[ff02::1]",
            "http://[::ffff:10.0.0.1]",
            "http://[::ffff:7f00:1]",
            "http://[64:ff9b::a00:1]",
            // localhost spellings
            "http://LOCALHOST",
            "http://localhost.",
            "http://a.localhost:80",
            // not an http(s) target with a plain host
            "ftp://example.com",
            "https://example.com/some/path",
            "https://example.com?x=1",
            "https://example.com#frag",
            "http://",
        ] {
            assert!(
                !is_safe_proxy_target_inner(target),
                "{target} must be refused"
            );
        }
    }

    #[test]
    fn should_accept_public_targets_in_url_and_bare_forms() {
        for target in [
            "https://example.com",
            "https://example.com/",
            "http://example.com:8080",
            "example.com:8443",
            "http://[2001:4860:4860::8888]",
            "http://100.63.255.255",
            "http://100.128.0.1",
            "http://[64:ff9b::808:808]",
        ] {
            assert!(
                is_safe_proxy_target_inner(target),
                "{target} must be allowed"
            );
        }
    }

    #[test]
    fn an_allowlisted_target_matches_only_its_own_host_and_port() {
        let allowed = ["10.1.2.3:29080".to_string()];

        assert!(is_safe_proxy_target("http://10.1.2.3:29080", &allowed));
        assert!(is_safe_proxy_target("10.1.2.3:29080", &allowed));
        assert!(!is_safe_proxy_target("http://10.1.2.3:29081", &allowed));
        assert!(!is_safe_proxy_target("http://10.1.2.4:29080", &allowed));
        // userinfo cannot borrow an allowlisted authority
        assert!(!is_safe_proxy_target(
            "http://10.1.2.3:29080@10.9.9.9",
            &allowed
        ));
        assert!(!is_safe_proxy_target(
            "http://10.1.2.3:29080@example.com",
            &allowed
        ));
        // a target without a port uses its scheme's default port
        let default_port = ["10.1.2.3:443".to_string()];
        assert!(is_safe_proxy_target("https://10.1.2.3", &default_port));
        assert!(!is_safe_proxy_target("http://10.1.2.3", &default_port));
    }
}

#[cfg(test)]
mod classify_tests {
    use super::*;

    #[actix_web::test]
    async fn a_refused_connection_is_a_bad_gateway() {
        let err = reqwest::Client::new()
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            classify_reqwest_error(&err),
            (StatusCode::BAD_GATEWAY, "upstream_connect")
        );
    }

    #[actix_web::test]
    async fn a_server_that_never_answers_is_a_gateway_timeout() {
        // Accepts connections at the OS level and never replies.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let err = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(50))
            .build()
            .unwrap()
            .get(url)
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            classify_reqwest_error(&err),
            (StatusCode::GATEWAY_TIMEOUT, "upstream_timeout")
        );
        drop(listener);
    }
}
