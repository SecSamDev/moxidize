use std::{
    collections::{BTreeMap, HashMap},
    sync::{Mutex, OnceLock},
};

use actix_web::{
    http::Uri,
    web::{self, Data},
    HttpMessage, HttpRequest, HttpResponse, HttpResponseBuilder, Responder,
};
use moxidize_core::{
    action::TestActionType,
    err::{MoxidizeError, MoxidizeResult},
    tasks::{AgentTask, AgentTaskResult},
};
use reqwest::RequestBuilder;
use rhai::Scope;
use serde_json::Value;

use crate::{state::ServerState, utils::now_milliseconds};

const MAX_PROXY_BODY_BYTES: usize = 10 * 1024 * 1024;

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

/// Returns false if the proxy authority resolves to a loopback, link-local, or RFC-1918 address.
/// In tests the check is bypassed so httpmock servers on 127.0.0.1 can be used as targets.
fn is_safe_proxy_target(authority: &str) -> bool {
    #[cfg(test)]
    return true;
    #[cfg(not(test))]
    is_safe_proxy_target_inner(authority)
}

pub fn proxy_config(cfg: &mut web::ServiceConfig) {
    cfg.default_service(web::to(proxy_request));
}

async fn proxy_request(
    req: HttpRequest,
    stream: web::Payload,
    state: Data<ServerState>,
) -> impl Responder {
    if let Some(cl_header) = req.headers().get(actix_web::http::header::CONTENT_LENGTH) {
        if cl_header
            .to_str()
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .is_some_and(|n| n > MAX_PROXY_BODY_BYTES)
        {
            return HttpResponse::PayloadTooLarge();
        }
    }
    let content_type = req.content_type();
    let start = now_milliseconds();

    // Resolve agent first so we can pick the per-run remote server URL.
    let peer = req
        .connection_info()
        .peer_addr()
        .unwrap_or_default()
        .to_string();
    let forwarded_for = req
        .headers()
        .get("X-Forwarded-For")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(|s| s.trim().to_string());
    let agent_ip = forwarded_for.as_deref().unwrap_or(&peer);
    log::debug!(
        "Proxy request: {} {} (agent ip={})",
        req.method(),
        req.uri(),
        agent_ip
    );

    let agent = match state.services.agent_from_ip(agent_ip) {
        Ok(v) => v,
        Err(_) => {
            log::warn!("Proxy request from unknown IP {}", agent_ip);
            return HttpResponse::Unauthorized();
        }
    };

    // Validate REMOTE_SERVER before forwarding (SSRF prevention).
    // Per-run override takes precedence over scenario-level and env var.
    let remote_server = match state
        .services
        .remote_server_for_agent(&agent.id)
        .or_else(|_| state.services.remote_server())
    {
        Ok(s) if !s.is_empty() => s,
        Ok(_) | Err(_) => {
            log::warn!("Proxy request received but REMOTE_SERVER is not configured");
            return HttpResponse::BadGateway();
        }
    };
    if !is_safe_proxy_target(&remote_server) {
        log::error!(
            "Proxy SSRF guard: refusing to forward to unsafe target '{}'",
            remote_server
        );
        return HttpResponse::BadGateway();
    }
    let client = generate_client(&req, &state);
    let task = state.services.get_next_task_for_agent(&agent.id);
    let bytes = match stream.to_bytes().await {
        Ok(v) => v.as_ref().to_vec(),
        Err(_) => Vec::new(),
    };
    if let Some(task) = task {
        if let TestActionType::HttpRequest = task.action {
            let script = match task.parameters.get("script") {
                Some(v) => v.try_into().unwrap_or_default(),
                None => "",
            };
            let mut headers = BTreeMap::new();
            for (n, v) in req.headers() {
                headers.insert(n.to_string(), v.to_str().unwrap_or_default().to_string());
            }
            let body = if content_type == "application/json" {
                Some(serde_json::from_slice(&bytes).unwrap_or_default())
            } else {
                None
            };
            let result = evaluate_request_script(&script, headers, body);
            state
                .services
                .set_task_as_executed(make_task_result(task, &agent.id, start, result));
        }
    }
    let client = client.body(bytes);
    let response = match client.send().await {
        Ok(v) => v,
        Err(e) => {
            if let Some(task) = state.services.get_next_task_for_agent(&agent.id) {
                if let TestActionType::HttpResponse = task.action {
                    let result = Err(MoxidizeError::Other(e.to_string()));
                    state
                        .services
                        .set_task_as_executed(make_task_result(task, &agent.id, start, result));
                }
            }
            return HttpResponse::InternalServerError();
        }
    };
    let response_status = response.status();
    log::debug!(
        "Proxy response: {} {} → {}",
        req.method(),
        req.uri(),
        response_status.as_u16()
    );
    let mut ret = HttpResponseBuilder::new(response_status);
    let content_type = response
        .headers()
        .get("Content-Type")
        .map(|v| v.to_str().unwrap_or_default())
        .unwrap_or_default()
        .to_string();

    let mut headers = BTreeMap::new();
    for (n, v) in response.headers() {
        headers.insert(n.to_string(), v.to_str().unwrap_or_default().to_string());
        ret.insert_header((n.as_str(), v.to_str().unwrap_or_default()));
    }

    let bytes = response.bytes().await.unwrap_or_default().as_ref().to_vec();
    let body = if content_type == "application/json" {
        Some(serde_json::from_slice(&bytes).unwrap_or_default())
    } else {
        None
    };

    if let Some(task) = state.services.get_next_task_for_agent(&agent.id) {
        if let TestActionType::HttpResponse = task.action {
            let script = match task.parameters.get("script") {
                Some(v) => v.try_into().unwrap_or_default(),
                None => "",
            };
            let result = evaluate_response_script(script, headers, response_status.as_u16(), body);
            state
                .services
                .set_task_as_executed(make_task_result(task, &agent.id, start, result));
        }
    }
    ret
}

fn make_task_result(
    task: AgentTask,
    agent_id: &str,
    start: i64,
    result: MoxidizeResult<()>,
) -> AgentTaskResult {
    AgentTaskResult {
        scene_id: task.scene_id,
        phase_index: task.phase_index,
        id: task.id,
        action: task.action,
        agent: agent_id.to_string(),
        start,
        end: now_milliseconds(),
        limit: task.limit,
        parameters: task.parameters,
        run_id: task.run_id,
        result,
    }
}

/// Shared engine created once; immutable after construction.
/// `rhai::Engine` is `Send + Sync` in Rhai ≥ 1.x.
fn rhai_engine() -> &'static rhai::Engine {
    static ENGINE: OnceLock<rhai::Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(10_000);
        engine.set_max_call_levels(32);
        engine.set_max_string_size(64 * 1024);
        engine.set_max_array_size(1_024);
        engine.set_max_map_size(1_024);
        engine
    })
}

/// AST cache keyed by script source. Compiles each unique script once.
fn compiled_ast(script: &str) -> Result<rhai::AST, rhai::ParseError> {
    static CACHE: OnceLock<Mutex<HashMap<String, rhai::AST>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(ast) = guard.get(script) {
        return Ok(ast.clone());
    }
    let ast = rhai_engine().compile(script)?;
    guard.insert(script.to_string(), ast.clone());
    Ok(ast)
}

fn headers_to_rhai_map(headers: BTreeMap<String, String>) -> rhai::Map {
    headers
        .into_iter()
        .map(|(k, v)| (k.into(), rhai::Dynamic::from(v)))
        .collect()
}

fn json_to_rhai(value: Value) -> rhai::Dynamic {
    match value {
        Value::Bool(b) => rhai::Dynamic::from(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rhai::Dynamic::from(i)
            } else if let Some(f) = n.as_f64() {
                rhai::Dynamic::from(f)
            } else {
                rhai::Dynamic::UNIT
            }
        }
        Value::String(s) => rhai::Dynamic::from(s),
        Value::Array(arr) => {
            let v: Vec<rhai::Dynamic> = arr.into_iter().map(json_to_rhai).collect();
            rhai::Dynamic::from(v)
        }
        Value::Object(map) => {
            let m: rhai::Map = map
                .into_iter()
                .map(|(k, v)| (k.into(), json_to_rhai(v)))
                .collect();
            rhai::Dynamic::from(m)
        }
        Value::Null => rhai::Dynamic::UNIT,
    }
}

fn run_rhai_eval(scope: &mut Scope, script: &str) -> Result<(), MoxidizeError> {
    let ast = compiled_ast(script)
        .map_err(|e| MoxidizeError::InvalidInput(format!("Rhai compile error: {e}")))?;
    match rhai_engine().eval_ast_with_scope::<bool>(scope, &ast) {
        Ok(true) => Ok(()),
        Ok(false) => Err(MoxidizeError::Other("Script returned false".into())),
        Err(e) => Err(MoxidizeError::Other(e.to_string())),
    }
}

pub(crate) fn evaluate_request_script(
    script: &str,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
) -> Result<(), MoxidizeError> {
    let mut scope = Scope::new();
    scope.set_value("headers", headers_to_rhai_map(headers));
    if let Some(body) = body {
        scope.set_value("body", json_to_rhai(body));
    }
    run_rhai_eval(&mut scope, script)
}

pub(crate) fn evaluate_response_script(
    script: &str,
    headers: BTreeMap<String, String>,
    status_code: u16,
    body: Option<Value>,
) -> Result<(), MoxidizeError> {
    let mut scope = Scope::new();
    scope.set_value("headers", headers_to_rhai_map(headers));
    scope.set_value("status_code", status_code as i64);
    if let Some(body) = body {
        scope.set_value("body", json_to_rhai(body));
    }
    run_rhai_eval(&mut scope, script)
}

fn generate_client(req: &HttpRequest, state: &ServerState) -> RequestBuilder {
    let server = state.services.remote_server().unwrap_or_default();
    let uri = req.uri();
    let mut url = Uri::builder();
    if let Some(scheme) = uri.scheme_str() {
        url = url.scheme(scheme);
    }
    if let Some(v) = uri.path_and_query() {
        url = url.path_and_query(v.clone());
    }
    url = url.authority(server);
    let url = url.build().unwrap_or_default().to_string();
    let mut request = reqwest::Client::new().request(req.method().clone(), &url);
    for (name, value) in req.headers() {
        let val = match value.to_str() {
            Ok(v) => v,
            Err(_) => continue,
        };
        let name = name.as_str();
        log::info!("Header: {}", name);
        if name == "Host" {
            continue;
        }
        request = request.header(name, val);
    }
    request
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
