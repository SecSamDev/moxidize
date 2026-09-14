use crate::services::ServerServices;
use moxidize_core::{
    api::{agent::ConnectAgent, TestingReport},
    err::{MoxidizeError, MoxidizeResult},
    scenario::TestScenario,
    tasks::{AgentTask, AgentTaskResult},
};
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct MockServerServices {
    pub next_tasks: Arc<Mutex<VecDeque<AgentTask>>>,
    pub completed_tasks: Arc<Mutex<Vec<AgentTaskResult>>>,
    pub remote_server: Option<String>,
}

impl MockServerServices {
    pub fn new() -> Self {
        Self {
            next_tasks: Arc::new(Mutex::new(VecDeque::new())),
            completed_tasks: Arc::new(Mutex::new(Vec::new())),
            remote_server: None,
        }
    }

    pub fn new_with_remote(remote: String) -> Self {
        Self {
            next_tasks: Arc::new(Mutex::new(VecDeque::new())),
            completed_tasks: Arc::new(Mutex::new(Vec::new())),
            remote_server: Some(remote),
        }
    }

    pub fn queue_task(&self, task: AgentTask) {
        self.next_tasks.lock().unwrap().push_back(task);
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
        self.remote_server()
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
        self.next_tasks.lock().unwrap().pop_front()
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

    fn agent_from_ip(&self, _ip: &str) -> MoxidizeResult<ConnectAgent> {
        Ok(ConnectAgent::default())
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
    fn reload_file_scenarios(&self) -> moxidize_core::err::MoxidizeResult<usize> {
        Ok(0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controllers::proxy::{evaluate_request_script, evaluate_response_script};
    use serde_json::json;

    #[test]
    fn test_evaluate_request_script_success() {
        let script = r#"headers["Content-Type"] == "application/json" && body.name == "test""#;
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        let body = json!({"name": "test"});

        let result = evaluate_request_script(script, headers, Some(body));
        assert!(result.is_ok());
    }

    #[test]
    fn test_evaluate_request_script_failure() {
        let script = r#"headers["Content-Type"] == "application/json" && body.name == "wrong""#;
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        let body = json!({"name": "test"});

        let result = evaluate_request_script(script, headers, Some(body));
        assert!(result.is_err());
    }

    #[test]
    fn test_evaluate_request_script_error() {
        let script = "invalid syntax";
        let headers = BTreeMap::new();

        let result = evaluate_request_script(script, headers, None);
        assert!(result.is_err());
    }

    #[test]
    fn test_evaluate_response_script_success() {
        let script = r#"status_code == 200 && headers["Server"] == "nginx""#;
        let mut headers = BTreeMap::new();
        headers.insert("Server".to_string(), "nginx".to_string());
        let body = json!({"status": "ok"});

        let result = evaluate_response_script(script, headers, 200, Some(body));
        assert!(result.is_ok());
    }

    #[test]
    fn test_evaluate_response_script_failure() {
        let script = "status_code == 200 && headers.Server == 'nginx'";
        let mut headers = BTreeMap::new();
        headers.insert("Server".to_string(), "nginx".to_string());
        let body = json!({"status": "ok"});

        let result = evaluate_response_script(script, headers, 404, Some(body));
        assert!(result.is_err());
    }

    #[test]
    fn test_evaluate_response_script_error() {
        let script = "status_code == 200 && headers.Server == 'nginx'";
        let headers = BTreeMap::new();

        let result = evaluate_response_script(script, headers, 200, None);
        assert!(result.is_err());
    }
}

// ── Integration tests ──────────────────────────────────────────────────────────
#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::{
        actors::logs::LogServer,
        controllers::proxy::proxy_config,
        services::{auth::InMemoryTokenStore, credentials::CredentialStore},
        state::ServerState,
    };
    use actix::Actor;
    use actix_web::{test, web, App};
    use httpmock::prelude::*;
    use moxidize_core::{
        action::TestActionType,
        parameters::{TestParameter, TestParameters},
    };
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

    fn make_request_task(id: u32, script: &str) -> AgentTask {
        let mut params = TestParameters::new();
        params.insert("script", TestParameter::Text(script.to_string()));
        AgentTask {
            id,
            action: TestActionType::HttpRequest,
            parameters: params,
            ..Default::default()
        }
    }

    fn make_response_task(id: u32, script: &str) -> AgentTask {
        let mut params = TestParameters::new();
        params.insert("script", TestParameter::Text(script.to_string()));
        AgentTask {
            id,
            action: TestActionType::HttpResponse,
            parameters: params,
            ..Default::default()
        }
    }

    fn build_state(svc: MockServerServices) -> ServerState {
        let log_server = LogServer::new().start();
        ServerState {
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

    // Helper: builds an Actix test app wired to the given services.
    // Request URIs must include the scheme (e.g. "http://localhost/path") so that
    // generate_client() can reconstruct a valid forwarded URL.
    macro_rules! build_app {
        ($svc:expr) => {{
            let state = build_state($svc);
            test::init_service(
                App::new()
                    .app_data(web::Data::new(state))
                    .configure(proxy_config),
            )
            .await
        }};
    }

    #[actix_web::test]
    async fn request_task_passes_when_headers_match() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(200).body("ok");
            })
            .await;

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        svc.queue_task(make_request_task(
            1,
            r#"headers["content-type"] == "application/json""#,
        ));

        let app = build_app!(svc.clone());

        let req = test::TestRequest::post()
            .uri("http://localhost/api/data")
            .insert_header(("content-type", "application/json"))
            .set_payload(r#"{"name":"test"}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let completed = svc.get_completed_tasks();
        assert_eq!(completed.len(), 1);
        assert!(
            completed[0].result.is_ok(),
            "script should pass with matching header"
        );
    }

    #[actix_web::test]
    async fn request_task_fails_when_body_field_wrong() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(200).body("ok");
            })
            .await;

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        svc.queue_task(make_request_task(2, r#"body.name == "expected""#));

        let app = build_app!(svc.clone());

        let req = test::TestRequest::post()
            .uri("http://localhost/api/data")
            .insert_header(("content-type", "application/json"))
            .set_payload(r#"{"name":"wrong"}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let completed = svc.get_completed_tasks();
        assert_eq!(completed.len(), 1);
        assert!(
            completed[0].result.is_err(),
            "script should fail with wrong body field"
        );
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

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        // no task queued

        let app = build_app!(svc.clone());

        let req = test::TestRequest::get()
            .uri("http://localhost/health")
            .to_request();
        let resp = test::call_service(&app, req).await;

        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(svc.get_completed_tasks().len(), 0);
    }

    #[actix_web::test]
    async fn response_task_passes_when_status_200() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(200).body("ok");
            })
            .await;

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        // The proxy pops one task for the request slot, then another for the response slot.
        // A response-only test therefore needs a dummy request task in the first slot.
        svc.queue_task(make_request_task(3, "true"));
        svc.queue_task(make_response_task(4, "status_code == 200"));

        let app = build_app!(svc.clone());

        let req = test::TestRequest::get()
            .uri("http://localhost/api/check")
            .to_request();
        let _ = test::call_service(&app, req).await;

        let completed = svc.get_completed_tasks();
        assert_eq!(completed.len(), 2);
        // NOTE: the `headers` variable in the response script currently reflects
        // req.headers() (the incoming request), not response.headers(). This is a
        // known bug in proxy.rs lines 89–92 that will be fixed separately.
        assert!(
            completed[1].result.is_ok(),
            "status_code == 200 should pass"
        );
    }

    #[actix_web::test]
    async fn response_task_fails_when_status_unexpected() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(404).body("not found");
            })
            .await;

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        svc.queue_task(make_request_task(5, "true"));
        svc.queue_task(make_response_task(6, "status_code == 200"));

        let app = build_app!(svc.clone());

        let req = test::TestRequest::get()
            .uri("http://localhost/api/missing")
            .to_request();
        let _ = test::call_service(&app, req).await;

        let completed = svc.get_completed_tasks();
        assert_eq!(completed.len(), 2);
        assert!(
            completed[1].result.is_err(),
            "status_code 404 should fail script expecting 200"
        );
    }

    #[actix_web::test]
    async fn request_and_response_tasks_both_recorded() {
        disable_proxy_for_localhost();
        let server = MockServer::start_async().await;
        let _m = server
            .mock_async(|when, then| {
                when.any_request();
                then.status(200)
                    .header("content-type", "application/json")
                    .body(r#"{"result":"ok"}"#);
            })
            .await;

        let svc = MockServerServices::new_with_remote(server.address().to_string());
        svc.queue_task(make_request_task(
            7,
            r#"headers["content-type"] == "application/json""#,
        ));
        svc.queue_task(make_response_task(8, "status_code == 200"));

        let app = build_app!(svc.clone());

        let req = test::TestRequest::post()
            .uri("http://localhost/api/submit")
            .insert_header(("content-type", "application/json"))
            .set_payload(r#"{"value":42}"#)
            .to_request();
        let _ = test::call_service(&app, req).await;

        let completed = svc.get_completed_tasks();
        assert_eq!(
            completed.len(),
            2,
            "both request and response tasks should be recorded"
        );
        assert!(completed[0].result.is_ok(), "request task should pass");
        assert!(completed[1].result.is_ok(), "response task should pass");
    }
}
