use std::{collections::BTreeMap, time::Instant};

use actix_web::{
    http::{header::HeaderMap, StatusCode},
    web::{self, Bytes, Data},
    HttpRequest, HttpResponse,
};
use futures_util::StreamExt;
use moxidize_core::api::agent::ConnectAgent;

use crate::{
    domains::capture::{
        CaptureClient, CaptureError, CaptureRecord, CaptureRequest, CaptureResponse,
        CaptureUpstream, RhaiOutcome, CAPTURE_SCHEMA,
    },
    services::capture::{
        body::{describe_body, parse_json_body},
        now_rfc3339,
        redact::{
            redact_headers, redact_json, scrub_headers, scrub_json, scrub_text, MIN_SCRUB_LEN,
        },
    },
    services::expectations::ObservedExchange,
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

/// Inner SSRF guard — always compiled so tests can call it directly.
fn is_safe_proxy_target_inner(authority: &str) -> bool {
    let host = authority.split(':').next().unwrap_or(authority).trim();
    if host.is_empty() {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return false;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        if ip.is_loopback() || ip.is_unspecified() {
            return false;
        }
        if let std::net::IpAddr::V4(v4) = ip {
            let o = v4.octets();
            // RFC-1918 and link-local blocks.
            if o[0] == 10
                || (o[0] == 172 && o[1] >= 16 && o[1] <= 31)
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
            {
                return false;
            }
        }
    }
    true
}

/// Returns false if the proxy authority resolves to a loopback, link-local, or RFC-1918
/// address, unless the operator listed it in `MOXIDIZE_PROXY_ALLOWED_TARGETS`.
fn is_safe_proxy_target(authority: &str, allowed: &[String]) -> bool {
    allowed
        .iter()
        .any(|a| a.eq_ignore_ascii_case(authority.trim()))
        || is_safe_proxy_target_inner(authority)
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

        // Redacting by name only finds secrets where they are expected. Remember the
        // values found (for the whole run) and scrub them out of everything else too:
        // a secret echoed under another key, in a URL, or in a later exchange.
        let known: Vec<String> = {
            let mut set = rt.known_secrets.lock().unwrap_or_else(|p| p.into_inner());
            for s in secrets {
                if s.chars().count() >= MIN_SCRUB_LEN {
                    set.insert(s);
                }
            }
            set.iter().cloned().collect()
        };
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
    let raw = raw.trim().trim_end_matches('/');
    for scheme in ["http://", "https://"] {
        if let Some(rest) = raw.strip_prefix(scheme) {
            return (raw.to_string(), rest.to_string());
        }
    }
    (format!("{default_scheme}://{raw}"), raw.to_string())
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
        ex.run_id = state.services.run_for_agent(&agent_id);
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

    // Attribute the request to a moxidize agent by source address. X-Forwarded-For is
    // only believed when the operator says there is a trusted proxy in front.
    let agent_ip = match (&ex.client.forwarded_for, cfg.trust_xff) {
        (Some(f), true) => f.split(',').next().unwrap_or("").trim().to_string(),
        _ => ex.client.peer.clone(),
    };
    log::debug!(
        "Proxy request: {} {} (client ip={})",
        ex.method,
        req.uri(),
        agent_ip
    );
    let agent = match state.services.agent_from_ip(&agent_ip) {
        Ok(a) => Some(a),
        Err(_) if cfg.allow_unknown_clients => None,
        Err(_) => {
            log::warn!("Proxy request from unknown IP {}", agent_ip);
            return ex.fail(
                StatusCode::UNAUTHORIZED,
                "unknown_client",
                format!("no agent is registered from {agent_ip}"),
            );
        }
    };
    ex.moxidize_agent = agent.as_ref().map(|a| a.id.clone());

    let default_scheme = req.uri().scheme_str().unwrap_or("https").to_string();
    let Some((base, authority, source)) = resolve_upstream(state, agent.as_ref(), &default_scheme)
    else {
        return ex.fail(
            StatusCode::BAD_GATEWAY,
            "no_upstream",
            "no remote server is configured for this request".into(),
        );
    };
    // The operator-set upstream is trusted; scenario-supplied targets are not.
    let configured_authority = cfg
        .upstream
        .as_deref()
        .map(|u| normalize_target(u, "https").1);
    let trusted =
        source == "configured" && configured_authority.as_deref() == Some(authority.as_str());
    if !trusted && !is_safe_proxy_target(&authority, &cfg.allowed_targets) {
        log::error!(
            "Proxy SSRF guard: refusing to forward to unsafe target '{}'",
            authority
        );
        return ex.fail(
            StatusCode::BAD_GATEWAY,
            "ssrf_blocked",
            format!("target '{authority}' is not allowed"),
        );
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

    let mut builder = state.proxy.client.request(req.method().clone(), &url);
    for (name, value) in req.headers().iter() {
        let n = name.as_str();
        if NOT_FORWARDED.contains(&n) || (n == "host" && !cfg.preserve_host) {
            continue;
        }
        builder = builder.header(n, value.as_bytes());
    }
    let response = match builder.body(body.to_vec()).send().await {
        Ok(v) => v,
        Err(e) => {
            let (status, kind) = if e.is_timeout() {
                (StatusCode::GATEWAY_TIMEOUT, "upstream_timeout")
            } else {
                (StatusCode::BAD_GATEWAY, "upstream_connect")
            };
            return ex.fail(status, kind, e.to_string());
        }
    };

    let status = response.status();
    log::debug!(
        "Proxy response: {} {} → {}",
        ex.method,
        req.uri(),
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
    let resp_bytes = match response.bytes().await {
        Ok(b) => b,
        Err(e) => {
            let kind = if e.is_timeout() {
                "upstream_timeout"
            } else {
                "upstream_connect"
            };
            let st = if e.is_timeout() {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            };
            return ex.fail(
                st,
                kind,
                format!("reading the upstream response failed: {e}"),
            );
        }
    };

    Reply {
        status: status.as_u16(),
        headers,
        body: resp_bytes,
    }
}

#[cfg(test)]
mod ssrf_tests {
    use super::is_safe_proxy_target_inner;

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
}
