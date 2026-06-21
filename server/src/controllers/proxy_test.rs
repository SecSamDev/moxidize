use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use moxidize_core::{
    api::{agent::ConnectAgent, TestingReport},
    err::{MoxidizeError, MoxidizeResult},
    scenario::TestScenario,
    tasks::{AgentTask, AgentTaskResult},
};
use crate::services::ServerServices;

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

    pub fn queue_task(&self, task: AgentTask) {
        self.next_tasks.lock().unwrap().push_back(task);
    }

    pub fn get_completed_tasks(&self) -> Vec<AgentTaskResult> {
        self.completed_tasks.lock().unwrap().clone()
    }
}

impl ServerServices for MockServerServices {
    fn remote_server(&self) -> MoxidizeResult<String> {
        self.remote_server.clone().ok_or_else(|| MoxidizeError::Other("No remote server configured".into()))
    }

    fn backup_db(&self, _location: &str) -> MoxidizeResult<()> { Ok(()) }
    fn register_new_agent(&self, _info: ConnectAgent) -> MoxidizeResult<()> { Ok(()) }
    fn get_agent_role_config(&self, _id: &str) -> Option<moxidize_core::api::agent::RoleRuntimeConfig> { None }
    fn unregister_agent(&self, _id: &str) -> MoxidizeResult<()> { Ok(()) }
    fn remove_agent(&self, _id: &str) -> MoxidizeResult<()> { Ok(()) }
    fn hash_state(&self) -> u64 { 0 }
    fn update_agent_task(&self, _task: AgentTask) -> MoxidizeResult<()> { Ok(()) }
    
    fn get_next_task_for_agent(&self, _agent: &str) -> Option<AgentTask> {
        self.next_tasks.lock().unwrap().pop_front()
    }

    fn upload_artifact(&self, _name: &str, _location: &str) -> MoxidizeResult<()> { Ok(()) }
    fn agent_log(&self, _agent: String, _file: String, _log: String) -> MoxidizeResult<()> { Ok(()) }
    fn execute_testing_scenario(&self, _id: String) -> MoxidizeResult<String> { Ok("run_id".to_string()) }
    fn stop_run(&self, _run_id: &str) -> MoxidizeResult<()> { Ok(()) }
    fn stop_testing_scenario(&self) -> MoxidizeResult<()> { Ok(()) }
    fn list_runs(&self) -> Vec<String> { vec![] }
    fn total_tasks_in_run(&self, _run_id: &str) -> u32 { 0 }
    fn create_testing_scenario(&self, _id: String, _scenario: &str) -> MoxidizeResult<()> { Ok(()) }
    fn get_testing_scenario(&self, _id: &str) -> MoxidizeResult<TestScenario> { 
        // This might need a real scenario or a mock. For now return something that won't crash if used.
        // Since TestScenario is likely complex, we might need to mock it or use a default.
        // However, the current code in proxy.rs doesn't use get_testing_scenario.
        // We'll just return a minimal one if needed, but for now we'll just return something.
        // For simplicity, we'll assume we can construct it or it's not used in the proxy tests.
        unimplemented!() 
    }
    fn get_scenario(&self, _id: &str) -> MoxidizeResult<TestScenario> { 
        unimplemented!() 
    }
    fn list_testing_scenarios(&self) -> Vec<String> { vec![] }
    fn list_scenarios(&self) -> Vec<String> { vec![] }
    fn list_agents(&self) -> Vec<String> { vec![] }
    
    fn set_task_as_executed(&self, task: AgentTaskResult) {
        self.completed_tasks.lock().unwrap().push(task);
    }

    fn agent_from_ip(&self, _ip: &str) -> MoxidizeResult<ConnectAgent> {
        // Return a dummy agent
        Ok(ConnectAgent {
            id: "test_agent".to_string(),
            role: moxidize_core::api::agent::Role::Test,
            version: SoftwareVersion { major: 1, minor: 0, patch: 0 },
            // ... other fields might be needed
        })
    }

    fn generate_report(&self) -> MoxidizeResult<TestingReport> { 
        unimplemented!() 
    }
    fn report_agent_versions(&self, _agent: &str, _report: moxidize_core::api::agent::SoftwareVersionReport) -> MoxidizeResult<Vec<moxidize_core::api::agent::SoftwareVersion>> {
        Ok(vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controllers::proxy::{evaluate_request_script, evaluate_response_script};
    use moxidize_core::action::TestActionType;
    use serde_json::json;

    #[test]
    fn test_evaluate_request_script_success() {
        let script = "headers.Content-Type == 'application/json' && body.name == 'test'";
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        let body = json!({"name": "test"});
        
        let result = evaluate_request_script(script, headers, Some(body));
        assert!(result.is_ok());
    }

    #[test]
    fn test_evaluate_request_script_failure() {
        let script = "headers.Content-Type == 'application/json' && body.name == 'wrong'";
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
        let script = "status_code == 200 && headers.Server == 'nginx'";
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
