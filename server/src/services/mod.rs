pub mod production;
pub mod auth;
pub mod credentials;
use moxidize_core::{api::{agent::{ConnectAgent, RoleRuntimeConfig, SoftwareVersion, SoftwareVersionReport}, TestingReport}, err::MoxidizeResult, scenario::TestScenario, tasks::{AgentTask, AgentTaskResult}};

pub trait ServerServices {
    /// Gets the remote server when intercepting requests
    fn remote_server(&self) -> MoxidizeResult<String>;

    fn backup_db(&self, location : &str) -> MoxidizeResult<()>;

    /// Registers a new agent
    fn register_new_agent(&self, info : ConnectAgent);

    fn get_agent_role_config(&self, id: &str) -> Option<RoleRuntimeConfig>;

    /// Removes disconnected agent from current connected list
    fn unregister_agent(&self, id : &str);

    /// Explicitly removes an agent from the persisted registry and rebalances pending work.
    fn remove_agent(&self, id: &str) -> MoxidizeResult<()>;

    /// Get scenario configuration state
    fn hash_state(&self) -> u64;

    /// Updates an agent task
    fn update_agent_task(&self, task : AgentTask);

    /// Gets the next scenario task for an agent
    fn get_next_task_for_agent(&self, agent : &str) -> Option<AgentTask>;

    /// Uploads an agent artifact
    fn upload_artifact(&self, name : &str, location : &str);

    /// Uploads an agent log
    fn agent_log(&self, agent : String, file : String, log : String);

    /// Queues a scenario for testing; returns the new run_id
    fn execute_testing_scenario(&self, id : String) -> MoxidizeResult<String>;

    /// Queues a scenario for testing with a specific lab; returns the new run_id
    fn start_scenario_with_lab(&self, id : String, lab_id: Option<String>) -> MoxidizeResult<String>;

    /// Queues a scenario for testing with all labs; returns the run_ids
    fn start_scenario_all_labs(&self, id : String) -> MoxidizeResult<Vec<String>>;

    /// Stop a specific run by run_id
    fn stop_run(&self, run_id: &str) -> MoxidizeResult<()>;

    /// Remove a scenario from the queue (stops all active runs)
    fn stop_testing_scenario(&self) -> MoxidizeResult<()>;

    /// List active run IDs
    fn list_runs(&self) -> Vec<String>;

    /// Number of tasks in a specific run
    fn total_tasks_in_run(&self, run_id: &str) -> u32;

    /// Creates a testing scenario based on a file
    fn create_testing_scenario(&self, id : String, scenario : &str) -> MoxidizeResult<()>;

    /// Gets a testing scenario: scenario created based on a file
    fn get_testing_scenario(&self, id : &str) -> MoxidizeResult<TestScenario>;

    /// Gets current testing scenario
    fn current_scenario(&self) -> MoxidizeResult<TestScenario>;

    /// Gets a scenario from a file
    fn get_scenario(&self, id : &str) -> MoxidizeResult<TestScenario>;

    /// List all testing scenarios
    fn list_testing_scenarios(&self) -> Vec<String>;

    /// List all file scenarios
    fn list_scenarios(&self) -> Vec<String>;
    /// List all agents
    fn list_agents(&self) -> Vec<String>;
    /// Sets a task as executed
    fn set_task_as_executed(&self, task : AgentTaskResult);

    fn agent_from_ip(&self, ip : &str) -> MoxidizeResult<ConnectAgent>;

    fn generate_report(&self) -> MoxidizeResult<TestingReport>;

    /// Records software versions reported by a detector agent.
    fn report_agent_versions(&self, agent: &str, report: SoftwareVersionReport) -> MoxidizeResult<Vec<SoftwareVersion>>;
}