use crate::services::{
    expectations::{ExpectationResult, ObservedExchange},
    mock::{MockDecision, MockMode, MockRequest, PatchFailure, UpstreamReply},
    Attribution, ServerServices,
};
use moxidize_core::{
    api::{agent::ConnectAgent, TestingReport},
    err::{MoxidizeError, MoxidizeResult},
    scenario::TestScenario,
    tasks::{AgentTask, AgentTaskResult},
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct MockServerServices {
    pub completed_tasks: Arc<Mutex<Vec<AgentTaskResult>>>,
    /// Exchanges the proxy reported, with the agent they were attributed to.
    pub observed: Arc<Mutex<Vec<(String, ObservedExchange)>>>,
    /// What `observe_exchange` answers with (expectations it resolved).
    pub canned_results: Arc<Mutex<Vec<ExpectationResult>>>,
    pub remote_server: Option<String>,
    /// Target of the agent's own run; wins over `remote_server`.
    pub agent_remote: Option<String>,
    /// The run every attributed agent is taking part in.
    pub run_id: Option<String>,
    /// When set, only these client IPs are attributed to an agent.
    pub known_ips: Option<Vec<String>>,
    /// Calls to `get_next_task_for_agent`, which reserves real work as a side effect.
    pub next_task_calls: Arc<AtomicUsize>,
    /// What `mock_decision` answers with.
    pub mock: Option<(MockMode, MockDecision)>,
    /// What `mock_patch` answers with (and the upstream replies it was asked about).
    pub patch: Option<Result<(Vec<String>, UpstreamReply), PatchFailure>>,
    pub patched_input: Arc<Mutex<Vec<UpstreamReply>>>,
    /// What `attribute_request` answers with.
    pub attribution: Option<Attribution>,
    /// Running mocking runs the agent is in.
    pub mock_runs: Vec<String>,
    /// The run id the proxy passed to `mock_decision`.
    pub mock_asked_run: Arc<Mutex<Option<Option<String>>>>,
}

impl MockServerServices {
    pub fn new() -> Self {
        Self {
            completed_tasks: Arc::new(Mutex::new(Vec::new())),
            observed: Arc::new(Mutex::new(Vec::new())),
            canned_results: Arc::new(Mutex::new(Vec::new())),
            remote_server: None,
            agent_remote: None,
            run_id: None,
            known_ips: None,
            next_task_calls: Arc::new(AtomicUsize::new(0)),
            mock: None,
            patch: None,
            patched_input: Arc::new(Mutex::new(Vec::new())),
            attribution: None,
            mock_runs: Vec::new(),
            mock_asked_run: Arc::new(Mutex::new(None)),
        }
    }

    pub fn new_with_remote(remote: String) -> Self {
        Self {
            remote_server: Some(remote),
            ..Self::new()
        }
    }

    pub fn observed(&self) -> Vec<(String, ObservedExchange)> {
        self.observed.lock().unwrap().clone()
    }

    pub fn get_completed_tasks(&self) -> Vec<AgentTaskResult> {
        self.completed_tasks.lock().unwrap().clone()
    }
}

impl ServerServices for MockServerServices {
    fn remote_server(&self) -> MoxidizeResult<String> {
        self.remote_server
            .clone()
            .ok_or_else(|| MoxidizeError::Other("No remote server configured".into()))
    }

    fn remote_server_for_agent(&self, _agent_id: &str) -> MoxidizeResult<String> {
        match &self.agent_remote {
            Some(r) => Ok(r.clone()),
            None => self.remote_server(),
        }
    }

    fn backup_db(&self, _location: &str) -> MoxidizeResult<()> {
        Ok(())
    }
    fn register_new_agent(&self, _info: ConnectAgent) {}
    fn get_agent_role_config(
        &self,
        _id: &str,
    ) -> Option<moxidize_core::api::agent::RoleRuntimeConfig> {
        None
    }
    fn unregister_agent(&self, _id: &str) {}
    fn remove_agent(&self, _id: &str) -> MoxidizeResult<()> {
        Ok(())
    }
    fn update_agent_task(&self, _task: AgentTask) {}

    fn get_next_task_for_agent(&self, _agent: &str) -> Option<AgentTask> {
        self.next_task_calls.fetch_add(1, Ordering::SeqCst);
        None
    }

    fn attribute_request(&self, _peer_ip: &str, _request: &MockRequest) -> Attribution {
        self.attribution.clone().unwrap_or(Attribution::Unclaimed)
    }
    fn mock_runs_for_agent(&self, _agent: &str) -> Vec<String> {
        self.mock_runs.clone()
    }
    fn mock_decision(
        &self,
        _agent: &str,
        run_id: Option<&str>,
        _request: &MockRequest,
    ) -> Option<(MockMode, MockDecision)> {
        *self.mock_asked_run.lock().unwrap() = Some(run_id.map(str::to_string));
        self.mock.clone()
    }
    fn mock_patch(
        &self,
        _agent: &str,
        _run_id: Option<&str>,
        _request: &MockRequest,
        reply: &UpstreamReply,
    ) -> Option<Result<(Vec<String>, UpstreamReply), PatchFailure>> {
        self.patched_input.lock().unwrap().push(reply.clone());
        self.patch.clone()
    }
    fn run_for_agent(&self, _agent: &str) -> Option<String> {
        self.run_id.clone()
    }

    fn observe_exchange(&self, agent: &str, exchange: ObservedExchange) -> Vec<ExpectationResult> {
        self.observed
            .lock()
            .unwrap()
            .push((agent.to_string(), exchange));
        self.canned_results.lock().unwrap().clone()
    }

    fn upload_artifact(&self, _name: &str, _location: &str) {}
    fn agent_log(&self, _agent: String, _file: String, _log: String) {}
    fn execute_testing_scenario(&self, _id: String) -> MoxidizeResult<String> {
        Ok("run_id".to_string())
    }
    fn start_scenario_with_lab(
        &self,
        _id: String,
        _lab_id: Option<String>,
    ) -> MoxidizeResult<String> {
        Ok("run_id".to_string())
    }
    fn start_scenario_all_labs(&self, _id: String) -> MoxidizeResult<Vec<String>> {
        Ok(vec![])
    }
    fn quick_run(
        &self,
        _config: moxidize_core::api::user_actions::QuickRunConfig,
    ) -> MoxidizeResult<String> {
        Ok("run_id".to_string())
    }
    fn stop_run(&self, _run_id: &str) -> MoxidizeResult<()> {
        Ok(())
    }
    fn stop_testing_scenario(&self) -> MoxidizeResult<()> {
        Ok(())
    }
    fn list_runs(&self) -> Vec<String> {
        vec![]
    }
    fn list_run_summaries(&self) -> Vec<moxidize_core::api::run::RunSummary> {
        vec![]
    }
    fn total_tasks_in_run(&self, _run_id: &str) -> u32 {
        0
    }
    fn create_testing_scenario(&self, _id: String, _scenario: &str) -> MoxidizeResult<()> {
        Ok(())
    }
    fn get_testing_scenario(&self, _id: &str) -> MoxidizeResult<TestScenario> {
        Err(MoxidizeError::NotFound("not found".to_string()))
    }
    fn get_scenario(&self, _id: &str) -> MoxidizeResult<TestScenario> {
        Err(MoxidizeError::NotFound("not found".to_string()))
    }
    fn list_testing_scenarios(&self) -> Vec<moxidize_core::scenario::TestingScenarioSummary> {
        vec![]
    }
    fn list_scenarios(&self) -> Vec<moxidize_core::scenario::ScenarioSummary> {
        vec![]
    }
    fn resync_testing_scenario(&self, _id: &str) -> MoxidizeResult<()> {
        Ok(())
    }
    fn list_agents(&self) -> Vec<moxidize_core::api::agent::AgentStatus> {
        vec![]
    }

    fn set_task_as_executed(&self, task: AgentTaskResult) {
        self.completed_tasks.lock().unwrap().push(task);
    }

    fn agent_from_ip(&self, ip: &str) -> MoxidizeResult<ConnectAgent> {
        match &self.known_ips {
            Some(known) if !known.iter().any(|k| k == ip) => {
                Err(MoxidizeError::NotFound(format!("no agent at {ip}")))
            }
            _ => Ok(ConnectAgent::default()),
        }
    }

    fn generate_report(&self, _run_id: Option<&str>) -> MoxidizeResult<TestingReport> {
        Err(MoxidizeError::NotFound("not found".to_string()))
    }

    fn get_run_tasks(&self, _run_id: &str) -> Option<crate::services::RunTasksResponse> {
        None
    }
    fn report_agent_versions(
        &self,
        _agent: &str,
        _report: moxidize_core::api::agent::SoftwareVersionReport,
    ) -> MoxidizeResult<Vec<moxidize_core::api::agent::SoftwareVersion>> {
        Ok(vec![])
    }
    fn next_build_task_for_agent(
        &self,
        _agent_id: &str,
    ) -> Option<moxidize_core::api::agent::BuildTask> {
        None
    }
    fn register_build_result(&self, _result: moxidize_core::api::agent::BuildResult) {}
    fn is_builder_agent(&self, _agent_id: &str) -> bool {
        false
    }
    fn record_agent_heartbeat(&self, _agent_id: &str) {}
    fn reload_file_scenarios(&self) -> MoxidizeResult<moxidize_core::api::ReloadOutcome> {
        Ok(Default::default())
    }
    fn update_vm_pool(
        &self,
        _spawner_id: &str,
        _report: moxidize_core::api::agent::VmStatusReport,
    ) {
    }
    fn next_deprovision_for_spawner(
        &self,
        _spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmDeprovisionRequest> {
        None
    }
    fn next_restore_for_spawner(
        &self,
        _spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmRestoreRequest> {
        None
    }
    fn is_vm_spawner(&self, _agent_id: &str) -> bool {
        false
    }
    fn record_artifact(&self, _name: &str, _url: &str) {}
    fn agent_has_reserved_task(&self, _agent_id: &str) -> bool {
        false
    }
    fn get_idle_executor_agent_ids(&self) -> Vec<String> {
        vec![]
    }
    fn list_agent_info(&self) -> Vec<moxidize_core::api::agent::ConnectAgent> {
        vec![]
    }
    fn get_run_summary(&self, _run_id: &str) -> Option<crate::services::RunSummary> {
        None
    }
    fn db_snapshot(&self) -> crate::repository::memory::Database {
        Default::default()
    }
}

// ── Integration tests ──────────────────────────────────────────────────────────
#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::{
        actors::logs::LogServer,
        config::ProxyConfig,
        controllers::proxy::proxy_config,
        domains::capture::{BodyKind, CaptureRecord},
        services::{
            auth::InMemoryTokenStore,
            capture::{redact::fingerprint, CaptureSink, MemoryCaptureSink},
            credentials::CredentialStore,
            evidence::EvidenceStore,
        },
        state::{ProxyRuntime, ServerState},
    };
    use actix::Actor;
    use actix_web::{test, web, App};
    use httpmock::prelude::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, RwLock};

    fn disable_proxy_for_localhost() {
        static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        ONCE.get_or_init(|| {
            // reqwest respects HTTP_PROXY/http_proxy from the environment; exclude local
            // addresses so the system proxy (if any) doesn't intercept mock server traffic.
            std::env::set_var("no_proxy", "127.0.0.1,localhost");
            std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        });
    }

    /// Config that lets the proxy reach the mock upstream on 127.0.0.1.
    fn allow(server: &MockServer) -> ProxyConfig {
        ProxyConfig {
            allowed_targets: vec![server.address().to_string()],
            ..Default::default()
        }
    }

    /// Builds the proxy runtime for a test, capturing into memory.
    fn runtime(cfg: ProxyConfig) -> (ProxyRuntime, Arc<MemoryCaptureSink>) {
        let mut rt = ProxyRuntime::build(cfg).expect("proxy runtime");
        let sink = Arc::new(MemoryCaptureSink::new());
        rt.capture = Some(sink.clone() as Arc<dyn CaptureSink>);
        (rt, sink)
    }

    fn build_state(svc: MockServerServices, proxy: ProxyRuntime) -> ServerState {
        let log_server = LogServer::new().start();
        ServerState {
            evidence: proxy.evidence.clone(),
            proxy,
            log_server,
            services: Arc::new(svc),
            scenarios: Arc::new(RwLock::new(vec![])),
            token_store: Arc::new(InMemoryTokenStore::new()),
            credentials: Arc::new(RwLock::new(CredentialStore::new())),
            agent_registry: Arc::new(Mutex::new(BTreeMap::new())),
            log_dir: Arc::new(PathBuf::from(".")),
            admin_users: Vec::new(),
        }
    }

    // Helper: builds an Actix test app wired to the given services and proxy config.
    // Returns the app and the in-memory capture sink.
    macro_rules! build_app {
        ($svc:expr, $cfg:expr) => {{
            let (rt, sink) = runtime($cfg);
            let state = build_state($svc, rt);
            let app = test::init_service(
                App::new()
                    .app_data(web::Data::new(state))
                    .configure(proxy_config),
            )
            .await;
            (app, sink)
        }};
    }

    #[actix_web::test]
    async fn no_task_queued_still_forwards_request() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(200).body("forwarded");
            })
            .await;

        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        // no task queued

        let (app, _sink) = build_app!(svc.clone(), allow(&server));

        let req = test::TestRequest::get()
            .uri("http://localhost/health")
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert!(svc.get_completed_tasks().is_empty());
    }

    // ── Test helpers for the forwarding behaviour ──────────────────────────────
    // These tests use origin-form URIs ("/path"), which is what a real client sends.
    // Tests written with full URIs could not catch a missing scheme.

    use httpmock::Method;
    use std::io::{Read, Write};
    use std::time::Duration;

    struct RawUpstream {
        addr: String,
        request: Arc<Mutex<Vec<u8>>>,
    }

    impl RawUpstream {
        fn request_text(&self) -> String {
            String::from_utf8_lossy(&self.request.lock().unwrap()).into_owned()
        }
        fn request_bytes(&self) -> Vec<u8> {
            self.request.lock().unwrap().clone()
        }
        fn config(&self) -> ProxyConfig {
            ProxyConfig {
                allowed_targets: vec![self.addr.clone()],
                ..Default::default()
            }
        }
    }

    fn http_response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\n").into_bytes();
        for (k, v) in headers {
            out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(body);
        out
    }

    fn request_complete(buf: &[u8]) -> bool {
        let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            return false;
        };
        let head = String::from_utf8_lossy(&buf[..end]).to_ascii_lowercase();
        let len = head
            .lines()
            .find_map(|l| {
                l.strip_prefix("content-length:")
                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
            })
            .unwrap_or(0);
        buf.len() >= end + 4 + len
    }

    /// One-shot upstream that records the exact bytes it receives and answers with a
    /// canned response. Lets tests look at headers and bodies byte for byte.
    fn raw_upstream(response: Vec<u8>) -> RawUpstream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let request = Arc::new(Mutex::new(Vec::new()));
        let captured = request.clone();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            sock.set_read_timeout(Some(Duration::from_secs(5))).ok();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                match sock.read(&mut tmp) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if request_complete(&buf) {
                            break;
                        }
                    }
                }
            }
            *captured.lock().unwrap() = buf;
            let _ = sock.write_all(&response);
            let _ = sock.flush();
        });
        RawUpstream { addr, request }
    }

    fn gzip(data: &[u8]) -> Vec<u8> {
        use flate2::{write::GzEncoder, Compression};
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn body_of(request: &[u8]) -> Vec<u8> {
        let end = request.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        request[end + 4..].to_vec()
    }

    fn lower_head(request: &str) -> String {
        request
            .split("\r\n\r\n")
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
    }

    fn json_server_mock<'a>(
        server: &'a MockServer,
        method: Method,
        path: &str,
        response: &str,
    ) -> httpmock::Mock<'a> {
        server.mock(|when, then| {
            when.method(method).path(path);
            then.status(200)
                .header("content-type", "application/json")
                .body(response);
        })
    }

    fn last(sink: &MemoryCaptureSink) -> CaptureRecord {
        sink.records().pop().expect("a capture record")
    }

    #[actix_web::test]
    async fn origin_form_get_forwards_path_query_and_returns_the_body() {
        let server = MockServer::start_async().await;
        let m = server
            .mock_async(|when, then| {
                when.method(GET)
                    .path("/api/config")
                    .query_param("long_polling", "true");
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"vaccines":[]}"#);
            })
            .await;
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        let req = test::TestRequest::get()
            .uri("/api/config?long_polling=true")
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/json"
        );
        assert_eq!(test::read_body(resp).await, r#"{"vaccines":[]}"#.as_bytes());
        m.assert_async().await;
        let rec = last(&sink);
        assert_eq!(rec.request.path, "/api/config");
        assert_eq!(rec.request.query.as_deref(), Some("long_polling=true"));
        assert_eq!(
            rec.response
                .as_ref()
                .unwrap()
                .message
                .body_json
                .as_ref()
                .unwrap()["vaccines"],
            serde_json::json!([])
        );
    }

    #[actix_web::test]
    async fn post_json_round_trips_request_and_response_bodies() {
        let server = MockServer::start_async().await;
        let m = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path("/api/register")
                    .header("content-type", "application/json")
                    .body(r#"{"api_key":"k"}"#);
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"agent":"a1","token":"t"}"#);
            })
            .await;
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, _sink) = build_app!(svc, allow(&server));

        let req = test::TestRequest::post()
            .uri("/api/register")
            .insert_header(("content-type", "application/json"))
            .set_payload(r#"{"api_key":"k"}"#)
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            test::read_body(resp).await,
            r#"{"agent":"a1","token":"t"}"#.as_bytes()
        );
        m.assert_async().await;
    }

    #[actix_web::test]
    async fn the_agents_own_run_target_wins_over_the_global_one() {
        let agent_server = MockServer::start_async().await;
        let global_server = MockServer::start_async().await;
        let hit = json_server_mock(&agent_server, GET, "/x", r#"{"from":"agent"}"#);
        let miss = json_server_mock(&global_server, GET, "/x", r#"{"from":"global"}"#);
        let mut svc =
            MockServerServices::new_with_remote(format!("http://{}", global_server.address()));
        svc.agent_remote = Some(format!("http://{}", agent_server.address()));
        let cfg = ProxyConfig {
            allowed_targets: vec![
                agent_server.address().to_string(),
                global_server.address().to_string(),
            ],
            ..Default::default()
        };
        let (app, _sink) = build_app!(svc, cfg);

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(
            test::read_body(resp).await,
            r#"{"from":"agent"}"#.as_bytes()
        );
        hit.assert_hits(1);
        miss.assert_hits(0);
    }

    #[actix_web::test]
    async fn unknown_client_is_rejected_by_default() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/x", "{}");
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.known_ips = Some(vec![]);
        let (app, sink) = build_app!(svc.clone(), allow(&server));

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 401);
        m.assert_hits(0);
        assert_eq!(svc.next_task_calls.load(Ordering::SeqCst), 0);
        assert_eq!(last(&sink).error.unwrap().kind, "unknown_client");
    }

    #[actix_web::test]
    async fn unknown_client_is_forwarded_and_recorded_unattributed_when_allowed() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/api/online", r#"{"ok":true}"#);
        let mut svc = MockServerServices::new();
        svc.known_ips = Some(vec![]);
        let cfg = ProxyConfig {
            upstream: Some(format!("http://{}", server.address())),
            allow_unknown_clients: true,
            ..Default::default()
        };
        let (app, sink) = build_app!(svc.clone(), cfg);

        let resp = test::call_service(
            &app,
            test::TestRequest::get().uri("/api/online").to_request(),
        )
        .await;

        assert_eq!(resp.status().as_u16(), 200);
        m.assert_hits(1);
        let rec = last(&sink);
        assert!(rec.moxidize_agent.is_none());
        assert_eq!(rec.upstream.unwrap().source, "configured");
        // Unattributed traffic belongs to no run: nothing is reported or reserved.
        assert_eq!(svc.next_task_calls.load(Ordering::SeqCst), 0);
        assert!(svc.observed().is_empty());
    }

    #[actix_web::test]
    async fn the_proxy_never_reserves_real_agent_work() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, _sink) = build_app!(svc.clone(), allow(&server));

        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(
            svc.next_task_calls.load(Ordering::SeqCst),
            0,
            "get_next_task_for_agent has side effects"
        );
        assert_eq!(svc.observed().len(), 1, "the exchange is reported instead");
    }

    #[actix_web::test]
    async fn x_forwarded_for_is_ignored_unless_trusted() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.known_ips = Some(vec!["10.9.9.9".into()]);
        let peer: std::net::SocketAddr = "203.0.113.5:4444".parse().unwrap();

        let (app, _s) = build_app!(svc.clone(), allow(&server));
        let req = test::TestRequest::get()
            .uri("/x")
            .peer_addr(peer)
            .insert_header(("x-forwarded-for", "10.9.9.9"))
            .to_request();
        assert_eq!(
            test::call_service(&app, req).await.status().as_u16(),
            401,
            "spoofed header must not attribute the request"
        );

        let cfg = ProxyConfig {
            trust_xff: true,
            ..allow(&server)
        };
        let (app, _s) = build_app!(svc, cfg);
        let req = test::TestRequest::get()
            .uri("/x")
            .peer_addr(peer)
            .insert_header(("x-forwarded-for", "10.9.9.9"))
            .to_request();
        assert_eq!(test::call_service(&app, req).await.status().as_u16(), 200);
    }

    #[actix_web::test]
    async fn private_scenario_targets_are_blocked_unless_allowlisted() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));

        let (app, sink) = build_app!(svc.clone(), ProxyConfig::default());
        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;
        assert_eq!(resp.status().as_u16(), 502);
        m.assert_hits(0);
        assert_eq!(last(&sink).error.unwrap().kind, "ssrf_blocked");

        let (app, _s) = build_app!(svc, allow(&server));
        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;
        assert_eq!(resp.status().as_u16(), 200);
        m.assert_hits(1);
    }

    #[actix_web::test]
    async fn the_configured_upstream_is_trusted_even_on_loopback() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/x", "{}");
        let cfg = ProxyConfig {
            upstream: Some(format!("http://{}", server.address())),
            ..Default::default()
        };
        let (app, _s) = build_app!(MockServerServices::new(), cfg);

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 200);
        m.assert_hits(1);
    }

    #[actix_web::test]
    async fn no_target_anywhere_is_a_recorded_502() {
        let (app, sink) = build_app!(MockServerServices::new(), ProxyConfig::default());
        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;
        assert_eq!(resp.status().as_u16(), 502);
        assert_eq!(last(&sink).error.unwrap().kind, "no_upstream");
    }

    #[actix_web::test]
    async fn gzip_request_bytes_reach_the_upstream_untouched_and_the_capture_decodes_them() {
        let upstream = raw_upstream(http_response(
            "200 OK",
            &[("Content-Type", "application/json")],
            b"{}",
        ));
        let payload = format!(r#"{{"data":"{}"}}"#, "x".repeat(4000));
        let wire = gzip(payload.as_bytes());
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, sink) = build_app!(svc, upstream.config());

        let req = test::TestRequest::post()
            .uri("/api/telemetry")
            .insert_header(("content-type", "application/json"))
            .insert_header(("content-encoding", "gzip"))
            .set_payload(wire.clone())
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            body_of(&upstream.request_bytes()),
            wire,
            "the upstream must get the compressed bytes"
        );
        assert!(lower_head(&upstream.request_text()).contains("content-encoding: gzip"));
        let rec = last(&sink);
        let msg = &rec.request.message;
        assert_eq!(
            msg.body_json.as_ref().unwrap()["data"]
                .as_str()
                .unwrap()
                .len(),
            4000
        );
        assert_eq!(msg.size_wire, wire.len());
        assert_eq!(msg.size_decoded, payload.len());
        assert!(msg.size_wire < msg.size_decoded);
    }

    #[actix_web::test]
    async fn gzip_response_is_passed_through_unchanged() {
        let wire = gzip(br#"{"ok":true}"#);
        let upstream = raw_upstream(http_response(
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("Content-Encoding", "gzip"),
            ],
            &wire,
        ));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, sink) = build_app!(svc, upstream.config());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.headers().get("content-encoding").unwrap(), "gzip");
        assert_eq!(test::read_body(resp).await.to_vec(), wire);
        assert_eq!(
            last(&sink).response.unwrap().message.body_json.unwrap()["ok"],
            true
        );
    }

    #[actix_web::test]
    async fn should_answer_502_when_the_upstream_body_exceeds_the_limit() {
        let upstream = raw_upstream(http_response(
            "200 OK",
            &[("Content-Type", "application/octet-stream")],
            &vec![b'x'; 4096],
        ));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let mut cfg = upstream.config();
        cfg.max_body_bytes = 1024;
        let (app, sink) = build_app!(svc, cfg);

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 502);
        assert_eq!(last(&sink).error.unwrap().kind, "body_too_large");
    }

    #[actix_web::test]
    async fn should_redact_secrets_in_the_query_and_in_form_bodies() {
        let upstream = raw_upstream(http_response("200 OK", &[], b"ok"));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, sink) = build_app!(svc, upstream.config());

        let req = test::TestRequest::post()
            .uri("/login?user=ana&token=query-secret-1")
            .insert_header(("content-type", "application/x-www-form-urlencoded"))
            .set_payload("a=1&password=form-secret-22")
            .to_request();
        test::call_service(&app, req).await;

        let rec = last(&sink);
        let text = serde_json::to_string(&rec).unwrap();
        assert!(!text.contains("query-secret-1"), "{text}");
        assert!(!text.contains("form-secret-22"), "{text}");
        assert!(rec
            .request
            .query
            .unwrap()
            .starts_with("user=ana&token=<redacted"));
        assert!(rec.redactions.iter().any(|r| r == "request.query"));
    }

    #[actix_web::test]
    async fn should_scrub_a_known_secret_from_the_path_of_a_later_exchange() {
        let upstream = raw_upstream(http_response("200 OK", &[], b"ok"));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, sink) = build_app!(svc, upstream.config());

        let first = test::TestRequest::get()
            .uri("/a")
            .insert_header(("x-api-key", "path-secret-999"))
            .to_request();
        test::call_service(&app, first).await;
        let second = test::TestRequest::get()
            .uri("/files/path-secret-999/download")
            .to_request();
        test::call_service(&app, second).await;

        let rec = last(&sink);
        assert!(
            !rec.request.path.contains("path-secret-999"),
            "{}",
            rec.request.path
        );
        assert!(rec.redactions.iter().any(|r| r == "request.path"));
    }

    #[actix_web::test]
    async fn headers_are_forwarded_once_and_hop_by_hop_headers_are_stripped() {
        let upstream = raw_upstream(http_response(
            "200 OK",
            &[
                ("Set-Cookie", "a=1"),
                ("Set-Cookie", "b=2"),
                ("Keep-Alive", "timeout=5"),
            ],
            b"ok",
        ));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, _s) = build_app!(svc, upstream.config());

        let req = test::TestRequest::get()
            .uri("/x")
            .insert_header(("x-api-key", "k1"))
            .insert_header(("connection", "keep-alive"))
            .insert_header(("te", "trailers"))
            .append_header(("x-multi", "a"))
            .append_header(("x-multi", "b"))
            .to_request();
        let resp = test::call_service(&app, req).await;

        let head = lower_head(&upstream.request_text());
        assert_eq!(
            head.matches("x-api-key: k1").count(),
            1,
            "X-API-Key must be sent exactly once:\n{head}"
        );
        assert!(!head.contains("\nte:"), "hop-by-hop te forwarded:\n{head}");
        assert!(
            head.contains("x-multi: a") && head.contains("x-multi: b"),
            "{head}"
        );
        assert_eq!(resp.headers().get_all("set-cookie").count(), 2);
        assert!(resp.headers().get("keep-alive").is_none());
        assert_eq!(resp.headers().get("via").unwrap(), "1.1 moxidize");
        assert_eq!(test::read_body(resp).await, "ok".as_bytes());
    }

    #[actix_web::test]
    async fn the_client_host_header_is_forwarded_by_default() {
        let upstream = raw_upstream(http_response("200 OK", &[], b"ok"));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, _s) = build_app!(svc, upstream.config());
        let req = test::TestRequest::get()
            .uri("/x")
            .insert_header(("host", "app.lab"))
            .to_request();
        let _ = test::call_service(&app, req).await;
        assert!(lower_head(&upstream.request_text()).contains("host: app.lab"));
    }

    #[actix_web::test]
    async fn the_target_host_is_used_when_preserve_host_is_off() {
        let upstream = raw_upstream(http_response("200 OK", &[], b"ok"));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let cfg = ProxyConfig {
            preserve_host: false,
            ..upstream.config()
        };
        let (app, _s) = build_app!(svc, cfg);
        let req = test::TestRequest::get()
            .uri("/x")
            .insert_header(("host", "app.lab"))
            .to_request();
        let _ = test::call_service(&app, req).await;
        let head = lower_head(&upstream.request_text());
        assert!(!head.contains("app.lab"), "{head}");
        assert!(head.contains(&format!("host: {}", upstream.addr)), "{head}");
    }

    #[actix_web::test]
    async fn redirects_are_returned_to_the_client_not_followed() {
        let upstream = raw_upstream(http_response(
            "302 Found",
            &[("Location", "/elsewhere")],
            b"",
        ));
        let svc = MockServerServices::new_with_remote(format!("http://{}", upstream.addr));
        let (app, _s) = build_app!(svc, upstream.config());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 302);
        assert_eq!(resp.headers().get("location").unwrap(), "/elsewhere");
    }

    #[actix_web::test]
    async fn a_slow_upstream_within_the_timeout_succeeds_like_a_long_poll() {
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.method(POST).path("/api/config");
                then.status(200)
                    .body("{}")
                    .delay(Duration::from_millis(1200));
            })
            .await;
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let cfg = ProxyConfig {
            upstream_timeout: Some(Duration::from_secs(10)),
            ..allow(&server)
        };
        let (app, sink) = build_app!(svc, cfg);

        let resp = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/config?long_polling=true")
                .to_request(),
        )
        .await;

        assert_eq!(resp.status().as_u16(), 200);
        assert!(last(&sink).duration_ms >= 1000.0);
    }

    #[actix_web::test]
    async fn an_upstream_timeout_is_a_504_and_is_recorded() {
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.method(GET).path("/slow");
                then.status(200).body("late").delay(Duration::from_secs(3));
            })
            .await;
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let cfg = ProxyConfig {
            upstream_timeout: Some(Duration::from_secs(1)),
            ..allow(&server)
        };
        let (app, sink) = build_app!(svc, cfg);

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/slow").to_request()).await;

        assert_eq!(resp.status().as_u16(), 504);
        assert_eq!(last(&sink).error.unwrap().kind, "upstream_timeout");
    }

    #[actix_web::test]
    async fn an_unreachable_upstream_is_a_502_with_a_json_error_and_a_record() {
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().to_string()
        };
        let svc = MockServerServices::new_with_remote(format!("http://{}", closed));
        let cfg = ProxyConfig {
            allowed_targets: vec![closed],
            ..Default::default()
        };
        let (app, sink) = build_app!(svc, cfg);

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 502);
        let body: serde_json::Value = serde_json::from_slice(&test::read_body(resp).await).unwrap();
        assert_eq!(body["kind"], "upstream_connect");
        assert_eq!(last(&sink).error.unwrap().kind, "upstream_connect");
    }

    #[actix_web::test]
    async fn an_oversized_body_is_a_413_and_never_reaches_the_upstream() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, POST, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let cfg = ProxyConfig {
            max_body_bytes: 10,
            ..allow(&server)
        };
        let (app, sink) = build_app!(svc, cfg);

        let req = test::TestRequest::post()
            .uri("/x")
            .set_payload(vec![b'a'; 100])
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 413);
        m.assert_hits(0);
        assert_eq!(last(&sink).error.unwrap().kind, "body_too_large");
    }

    #[actix_web::test]
    async fn secrets_never_reach_the_capture_but_fingerprints_do() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(
            &server,
            POST,
            "/api/register",
            r#"{"agent":"abc","token":"t0ken-value"}"#,
        );
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let cfg = ProxyConfig {
            client_id_header: Some("x-client-id".into()),
            ..allow(&server)
        };
        let (app, sink) = build_app!(svc, cfg);

        let req = test::TestRequest::post()
            .uri("/api/register")
            .insert_header(("content-type", "application/json"))
            .insert_header(("x-api-key", "s3cret-key"))
            .insert_header(("x-client-id", "abc"))
            .set_payload(r#"{"api_key":"s3cret-key","computer":"host1"}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let rec = last(&sink);
        let line = serde_json::to_string(&rec).unwrap();
        assert!(!line.contains("s3cret-key"), "api key leaked: {line}");
        assert!(!line.contains("t0ken-value"), "token leaked: {line}");
        assert_eq!(
            rec.request.message.headers["x-api-key"][0],
            fingerprint("s3cret-key")
        );
        let req_body = rec.request.message.body_json.as_ref().unwrap();
        assert_eq!(
            req_body["api_key"],
            fingerprint("s3cret-key"),
            "same secret gives the same fingerprint everywhere"
        );
        assert_eq!(req_body["computer"], "host1");
        let resp_body = rec
            .response
            .as_ref()
            .unwrap()
            .message
            .body_json
            .as_ref()
            .unwrap();
        assert_eq!(resp_body["token"], fingerprint("t0ken-value"));
        assert_eq!(resp_body["agent"], "abc");
        assert_eq!(rec.client_id.as_deref(), Some("abc"));
        assert_eq!(rec.request.message.body_kind, BodyKind::Json);
        for expected in [
            "request.headers.x-api-key",
            "request.body_json.api_key",
            "response.body_json.token",
        ] {
            assert!(
                rec.redactions.iter().any(|r| r == expected),
                "{expected} not in {:?}",
                rec.redactions
            );
        }
        assert!(rec.upstream.unwrap().url.ends_with("/api/register"));
    }

    #[actix_web::test]
    async fn disabling_header_redaction_stores_the_header_so_the_leak_check_can_fail() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let cfg = ProxyConfig {
            redact_headers: vec![],
            ..allow(&server)
        };
        let (app, sink) = build_app!(svc, cfg);

        let req = test::TestRequest::get()
            .uri("/x")
            .insert_header(("x-api-key", "s3cret-key"))
            .to_request();
        let _ = test::call_service(&app, req).await;

        assert!(serde_json::to_string(&last(&sink))
            .unwrap()
            .contains("s3cret-key"));
    }

    #[actix_web::test]
    async fn capture_sequence_follows_arrival_and_every_exchange_is_recorded() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        for _ in 0..3 {
            let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;
        }

        let seqs: Vec<u64> = sink.records().iter().map(|r| r.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
    }

    #[actix_web::test]
    async fn a_secret_echoed_under_an_unlisted_key_or_in_the_url_is_scrubbed() {
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.method(POST).path("/api/register");
                then.status(200)
                    .header("content-type", "application/json")
                    .header("x-debug", "got s3cret-key")
                    .body(r#"{"echo":"s3cret-key","note":"fine"}"#);
            })
            .await;
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        let req = test::TestRequest::post()
            .uri("/api/register?key=s3cret-key")
            .insert_header(("content-type", "application/json"))
            .insert_header(("x-api-key", "s3cret-key"))
            .set_payload(r#"{"computer":"host1"}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let rec = last(&sink);
        let line = serde_json::to_string(&rec).unwrap();
        assert!(!line.contains("s3cret-key"), "secret leaked: {line}");
        let body = rec
            .response
            .as_ref()
            .unwrap()
            .message
            .body_json
            .as_ref()
            .unwrap();
        assert_eq!(body["echo"], fingerprint("s3cret-key"));
        assert_eq!(body["note"], "fine");
        assert!(rec
            .redactions
            .iter()
            .any(|r| r == "response.body_json.echo"));
    }

    #[actix_web::test]
    async fn a_secret_learned_in_one_exchange_is_scrubbed_from_later_ones() {
        let server = MockServer::start_async().await;
        let _reg = json_server_mock(
            &server,
            POST,
            "/api/register",
            r#"{"token":"tok-abcdef123"}"#,
        );
        let _echo = json_server_mock(
            &server,
            GET,
            "/api/debug",
            r#"{"seen":"Bearer tok-abcdef123"}"#,
        );
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        let _ = test::call_service(
            &app,
            test::TestRequest::post().uri("/api/register").to_request(),
        )
        .await;
        let _ = test::call_service(
            &app,
            test::TestRequest::get().uri("/api/debug").to_request(),
        )
        .await;

        let records = sink.records();
        assert_eq!(records.len(), 2);
        assert!(!serde_json::to_string(&records[1])
            .unwrap()
            .contains("tok-abcdef123"));
    }

    #[actix_web::test]
    async fn attributed_exchanges_are_reported_with_parsed_json_and_headers() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, POST, "/api/register", r#"{"agent":"abc"}"#);
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc.clone(), allow(&server));

        let req = test::TestRequest::post()
            .uri("/api/register?a=1")
            .insert_header(("content-type", "application/json; charset=utf-8"))
            .insert_header(("x-client-id", "abc"))
            .set_payload(r#"{"computer":"host1"}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let seen = svc.observed();
        assert_eq!(seen.len(), 1);
        let (_, ex) = &seen[0];
        assert_eq!(
            (ex.method.as_str(), ex.path.as_str(), ex.status),
            ("POST", "/api/register", 200)
        );
        assert_eq!(ex.query.as_deref(), Some("a=1"));
        assert_eq!(ex.request_headers["x-client-id"], "abc");
        assert_eq!(
            ex.request_json.as_ref().unwrap()["computer"],
            "host1",
            "charset parameter must not hide the JSON"
        );
        assert_eq!(ex.response_json.as_ref().unwrap()["agent"], "abc");
        assert_eq!(ex.response_headers["via"], "1.1 moxidize");
        assert!(ex.error.is_none());
        assert_eq!(
            ex.seq,
            last(&sink).seq,
            "evidence points at the capture line"
        );
    }

    #[actix_web::test]
    async fn failed_exchanges_are_reported_with_the_error_so_expectations_can_fail() {
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().to_string()
        };
        let svc = MockServerServices::new_with_remote(format!("http://{closed}"));
        let cfg = ProxyConfig {
            allowed_targets: vec![closed],
            ..Default::default()
        };
        let (app, _sink) = build_app!(svc.clone(), cfg);

        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        let seen = svc.observed();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1.status, 502);
        assert!(seen[0]
            .1
            .error
            .as_deref()
            .unwrap()
            .starts_with("upstream_connect"));
    }

    #[actix_web::test]
    async fn expectations_resolved_by_an_exchange_are_recorded_with_it() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        *svc.canned_results.lock().unwrap() = vec![
            ExpectationResult {
                task_id: 9,
                action: "HttpResponse".into(),
                ok: true,
                error: None,
            },
            ExpectationResult {
                task_id: 10,
                action: "HttpRequest".into(),
                ok: false,
                error: Some("nope".into()),
            },
        ];
        let (app, sink) = build_app!(svc, allow(&server));

        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        let rec = last(&sink);
        assert_eq!(rec.rhai.len(), 2);
        assert_eq!((rec.rhai[0].task_id, rec.rhai[0].ok), (9, true));
        assert_eq!((rec.rhai[1].task_id, rec.rhai[1].ok), (10, false));
        assert_eq!(rec.rhai[1].error.as_deref(), Some("nope"));
    }

    // ── Per-run evidence ──────────────────────────────────────────────────────

    fn temp_store(tag: &str) -> Arc<EvidenceStore> {
        let p = std::env::temp_dir().join(format!(
            "mox-proxy-evidence-{}-{}-{}",
            tag,
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        Arc::new(EvidenceStore::open(&p).unwrap())
    }

    /// An app whose proxy files traffic under runs, with or without the global capture.
    macro_rules! evidence_app {
        ($svc:expr, $cfg:expr, $store:expr, $global_capture:expr) => {{
            let mut rt = ProxyRuntime::build($cfg)
                .unwrap()
                .with_evidence(Some($store.clone()));
            rt.capture = if $global_capture {
                Some(Arc::new(MemoryCaptureSink::new()) as Arc<dyn CaptureSink>)
            } else {
                None
            };
            let state = build_state($svc, rt);
            test::init_service(
                App::new()
                    .app_data(web::Data::new(state))
                    .configure(proxy_config),
            )
            .await
        }};
    }

    #[actix_web::test]
    async fn an_agents_traffic_is_filed_under_its_run_with_secrets_redacted() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(
            &server,
            POST,
            "/api/register",
            r#"{"token":"tok-abcdef123"}"#,
        );
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.run_id = Some("run-1".into());
        let store = temp_store("filed");
        let app = evidence_app!(svc, allow(&server), &store, true);

        let req = test::TestRequest::post()
            .uri("/api/register")
            .insert_header(("x-api-key", "s3cret-key"))
            .to_request();
        let _ = test::call_service(&app, req).await;
        let _ = test::call_service(
            &app,
            test::TestRequest::post().uri("/api/register").to_request(),
        )
        .await;

        // The mock's default agent has an empty id, so the file is named after `_`.
        let files = store.read_traffic("run-1");
        assert_eq!(
            files.len(),
            1,
            "one file per agent: {:?}",
            files.iter().map(|f| &f.0).collect::<Vec<_>>()
        );
        let records: Vec<CaptureRecord> = String::from_utf8_lossy(&files[0].1)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].run_id.as_deref(), Some("run-1"));
        assert!(records[0].seq < records[1].seq);
        let text = String::from_utf8_lossy(&files[0].1);
        assert!(
            !text.contains("s3cret-key") && !text.contains("tok-abcdef123"),
            "secret in the bundle's traffic: {text}"
        );
    }

    #[actix_web::test]
    async fn traffic_is_filed_even_when_the_global_capture_is_off() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.run_id = Some("run-9".into());
        let store = temp_store("evidence-only");
        let app = evidence_app!(svc, allow(&server), &store, false);

        for _ in 0..3 {
            let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;
        }

        let files = store.read_traffic("run-9");
        assert_eq!(files.len(), 1);
        let seqs: Vec<u64> = String::from_utf8_lossy(&files[0].1)
            .lines()
            .map(|l| serde_json::from_str::<CaptureRecord>(l).unwrap().seq)
            .collect();
        assert_eq!(
            seqs,
            vec![1, 2, 3],
            "evidence needs real sequence numbers without a capture sink"
        );
    }

    #[actix_web::test]
    async fn traffic_without_a_run_or_without_an_agent_is_not_filed_per_run() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let store = temp_store("none");

        // Attributed, but the agent is not in a running run.
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let app = evidence_app!(svc, allow(&server), &store, true);
        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        // In a run, but the client is not an agent.
        let mut svc = MockServerServices::new();
        svc.run_id = Some("run-2".into());
        svc.known_ips = Some(vec![]);
        let cfg = ProxyConfig {
            upstream: Some(format!("http://{}", server.address())),
            allow_unknown_clients: true,
            ..Default::default()
        };
        let app = evidence_app!(svc, cfg, &store, true);
        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert!(store.read_traffic("run-2").is_empty());
        assert!(store.list().is_empty());
        assert!(
            std::fs::read_dir(store.root()).unwrap().next().is_none(),
            "nothing may be created"
        );
    }

    #[actix_web::test]
    async fn no_client_id_is_recorded_unless_a_header_is_configured() {
        let server = MockServer::start_async().await;
        let _m = json_server_mock(&server, GET, "/x", "{}");
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        let req = test::TestRequest::get()
            .uri("/x")
            .insert_header(("x-client-id", "abc"))
            .to_request();
        let _ = test::call_service(&app, req).await;

        assert!(last(&sink).client_id.is_none());
    }

    // ── Mock mode ──────────────────────────────────────────────────────────────

    use crate::services::mock::MockReply;

    fn mock_reply(status: u16, body: &str) -> MockDecision {
        MockDecision::Reply(MockReply {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.as_bytes().to_vec(),
            delay: Duration::from_millis(0),
            rule: "down".into(),
            hit: 3,
        })
    }

    #[actix_web::test]
    async fn a_mock_rule_answers_without_contacting_the_upstream() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/api/x", r#"{"from":"upstream"}"#);
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.mock = Some((MockMode::Stub, mock_reply(503, r#"{"error":"down"}"#)));
        svc.run_id = Some("run-1".into());
        let (app, sink) = build_app!(svc.clone(), allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 503);
        assert_eq!(
            resp.headers()
                .get("x-moxidize-mock")
                .unwrap()
                .to_str()
                .unwrap(),
            "down"
        );
        assert_eq!(
            test::read_body(resp).await,
            r#"{"error":"down"}"#.as_bytes()
        );
        m.assert_hits(0);
        let rec = last(&sink);
        let mock = rec.mock.expect("the capture says it was a mock");
        assert_eq!((mock.rule.as_str(), mock.hit), ("down", 3));
        assert!(rec.upstream.is_none() && rec.error.is_none());
        assert_eq!(rec.response.unwrap().status, 503);
        // Expectations still see the exchange.
        assert_eq!(svc.observed().len(), 1);
        assert_eq!(svc.observed()[0].1.status, 503);
    }

    #[actix_web::test]
    async fn a_patch_rule_edits_the_upstream_reply_the_client_receives() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/api/x", r#"{"comm_config":{"sleep":3600}}"#);
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.patch = Some(Ok((
            vec!["fast".into()],
            UpstreamReply {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"comm_config":{"sleep":60}}"#.to_vec(),
            },
        )));
        let (app, sink) = build_app!(svc.clone(), allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            resp.headers()
                .get("x-moxidize-patched")
                .unwrap()
                .to_str()
                .unwrap(),
            "fast"
        );
        assert_eq!(
            test::read_body(resp).await,
            r#"{"comm_config":{"sleep":60}}"#.as_bytes()
        );
        m.assert_hits(1); // still forwarded
        let seen = svc.patched_input.lock().unwrap().clone();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].body, br#"{"comm_config":{"sleep":3600}}"#.to_vec());
        let rec = last(&sink);
        assert_eq!(
            rec.patched.expect("the capture says it was patched").rules,
            ["fast"]
        );
        assert!(rec.mock.is_none() && rec.upstream.is_some());
    }

    #[actix_web::test]
    async fn a_failing_patch_rule_answers_an_error_instead_of_the_unedited_reply() {
        let server = MockServer::start_async().await;
        json_server_mock(&server, GET, "/api/x", r#"{"a":1}"#);
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.patch = Some(Err(PatchFailure {
            rule: "broken".into(),
            message: "boom".into(),
        }));
        let (app, sink) = build_app!(svc, allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 500);
        let body = String::from_utf8(test::read_body(resp).await.to_vec()).unwrap();
        assert!(
            body.contains("mock_script_error") && body.contains("broken"),
            "{body}"
        );
        assert!(last(&sink).error.is_some());
    }

    #[actix_web::test]
    async fn without_a_matching_patch_the_reply_is_untouched() {
        let server = MockServer::start_async().await;
        json_server_mock(&server, GET, "/api/x", r#"{"a":1}"#);
        let svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        let (app, sink) = build_app!(svc, allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert!(resp.headers().get("x-moxidize-patched").is_none());
        assert_eq!(test::read_body(resp).await, r#"{"a":1}"#.as_bytes());
        assert!(last(&sink).patched.is_none());
    }

    #[actix_web::test]
    async fn stub_mode_forwards_what_no_rule_matches() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/api/x", r#"{"from":"upstream"}"#);
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.mock = Some((MockMode::Stub, MockDecision::NoMatch));
        let (app, sink) = build_app!(svc, allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(
            test::read_body(resp).await,
            r#"{"from":"upstream"}"#.as_bytes()
        );
        m.assert_hits(1);
        assert!(last(&sink).mock.is_none());
    }

    #[actix_web::test]
    async fn only_mode_refuses_what_no_rule_matches_even_with_an_upstream() {
        let server = MockServer::start_async().await;
        let m = json_server_mock(&server, GET, "/api/x", "{}");
        let mut svc = MockServerServices::new_with_remote(format!("http://{}", server.address()));
        svc.mock = Some((MockMode::Only, MockDecision::NoMatch));
        let (app, sink) = build_app!(svc, allow(&server));

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 501);
        m.assert_hits(0);
        assert_eq!(last(&sink).error.unwrap().kind, "mock_no_match");
    }

    #[actix_web::test]
    async fn only_mode_needs_no_upstream_at_all() {
        let mut svc = MockServerServices::new();
        svc.mock = Some((MockMode::Only, mock_reply(200, r#"{"ok":true}"#)));
        let (app, _sink) = build_app!(svc, ProxyConfig::default());

        let resp =
            test::call_service(&app, test::TestRequest::get().uri("/api/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(test::read_body(resp).await, r#"{"ok":true}"#.as_bytes());
    }

    #[actix_web::test]
    async fn a_failing_rule_is_a_recorded_500_naming_the_rule() {
        let mut svc = MockServerServices::new();
        svc.mock = Some((
            MockMode::Stub,
            MockDecision::Failed {
                rule: "bad".into(),
                message: "boom".into(),
            },
        ));
        let (app, sink) = build_app!(svc, ProxyConfig::default());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 500);
        let rec = last(&sink);
        let err = rec.error.unwrap();
        assert_eq!(err.kind, "mock_script_error");
        assert!(err.message.contains("bad") && err.message.contains("boom"));
    }

    #[actix_web::test]
    async fn a_claimed_request_goes_to_the_claiming_run_and_is_recorded_as_such() {
        let mut svc = MockServerServices::new();
        svc.attribution = Some(Attribution::Claimed {
            agent: ConnectAgent {
                id: "agent-9".into(),
                ..Default::default()
            },
            run_id: "run-b".into(),
            method: "session",
        });
        svc.mock = Some((MockMode::Only, mock_reply(200, "{}")));
        // The source address would have said another agent, in two runs.
        svc.mock_runs = vec!["run-a".into(), "run-b".into()];
        let (app, sink) = build_app!(svc.clone(), ProxyConfig::default());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(
            *svc.mock_asked_run.lock().unwrap(),
            Some(Some("run-b".to_string())),
            "mock rules of the claiming run answer"
        );
        let rec = last(&sink);
        assert_eq!(rec.moxidize_agent.as_deref(), Some("agent-9"));
        let att = rec.attribution.unwrap();
        assert_eq!(att.method, "session");
        assert_eq!(att.run_id.as_deref(), Some("run-b"));
        assert_eq!(att.agent, "agent-9");
    }

    #[actix_web::test]
    async fn two_claiming_runs_is_a_409_and_nothing_is_answered() {
        let mut svc = MockServerServices::new();
        svc.attribution = Some(Attribution::Ambiguous(vec!["run-a".into(), "run-b".into()]));
        svc.mock = Some((MockMode::Only, mock_reply(200, "{}")));
        let (app, sink) = build_app!(svc.clone(), ProxyConfig::default());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 409);
        assert!(svc.mock_asked_run.lock().unwrap().is_none());
        assert_eq!(last(&sink).error.unwrap().kind, "ambiguous_attribution");
    }

    #[actix_web::test]
    async fn the_source_address_is_ambiguous_when_the_agent_is_in_several_mocking_runs() {
        let mut svc = MockServerServices::new();
        svc.mock_runs = vec!["run-a".into(), "run-b".into()];
        svc.mock = Some((MockMode::Only, mock_reply(200, "{}")));
        let (app, sink) = build_app!(svc, ProxyConfig::default());

        let resp = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(resp.status().as_u16(), 409);
        assert_eq!(last(&sink).error.unwrap().kind, "ambiguous_attribution");
    }

    #[actix_web::test]
    async fn the_source_address_attribution_is_recorded_as_ip() {
        let mut svc = MockServerServices::new();
        svc.mock = Some((MockMode::Only, mock_reply(200, "{}")));
        let (app, sink) = build_app!(svc, ProxyConfig::default());

        let _ = test::call_service(&app, test::TestRequest::get().uri("/x").to_request()).await;

        assert_eq!(last(&sink).attribution.unwrap().method, "ip");
    }
}
