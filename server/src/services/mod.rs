pub mod attribution;
pub mod auth;
pub mod capture;
pub mod credentials;
pub mod evidence;
pub mod expectations;
pub mod mock;
pub mod production;
pub mod progress;
pub mod run_variables;
pub mod vm_pool;
use moxidize_core::{
    api::{
        agent::{
            BuildResult, BuildTask, ConnectAgent, RoleRuntimeConfig, SoftwareVersion,
            SoftwareVersionReport, VmStatusReport,
        },
        user_actions::QuickRunConfig,
        TestingReport,
    },
    err::MoxidizeResult,
    scenario::{ScenarioSummary, TestScenario, TestingScenarioSummary},
    tasks::{AgentTask, AgentTaskResult},
};

/// The outcome of asking the runs' attribution scripts about a request.
#[derive(Debug, Clone)]
pub enum Attribution {
    /// No run's script claimed it.
    Unclaimed,
    /// Exactly one run did.
    Claimed {
        agent: ConnectAgent,
        run_id: String,
        /// `script` (the script named the agent) or `session` (a known session key).
        method: &'static str,
    },
    /// Several runs did: the request cannot be given to one of them.
    Ambiguous(Vec<String>),
}

pub trait ServerServices: Send + Sync {
    /// Gets the remote server when intercepting requests
    fn remote_server(&self) -> MoxidizeResult<String>;

    /// Resolves the proxy target URL for the agent's current run.
    /// Priority: run's `remote_server_url` override → scenario's `remote_server` → Err.
    fn remote_server_for_agent(&self, agent_id: &str) -> MoxidizeResult<String>;

    fn backup_db(&self, location: &str) -> MoxidizeResult<()>;

    /// Registers a new agent
    fn register_new_agent(&self, info: ConnectAgent);

    fn get_agent_role_config(&self, id: &str) -> Option<RoleRuntimeConfig>;

    /// Removes disconnected agent from current connected list
    fn unregister_agent(&self, id: &str);

    /// Explicitly removes an agent from the persisted registry and rebalances pending work.
    fn remove_agent(&self, id: &str) -> MoxidizeResult<()>;

    /// Updates an agent task
    fn update_agent_task(&self, task: AgentTask);

    /// Gets the next scenario task for an agent
    fn get_next_task_for_agent(&self, agent: &str) -> Option<AgentTask>;

    /// True once after a run the agent took part in has ended and it has had no
    /// task since: the caller sends it `CleanTask` so it drops what the run kept.
    fn take_run_cleanup(&self, _agent: &str) -> bool {
        false
    }

    /// The running run `agent` is taking part in, if any. Used to file its traffic
    /// under that run's evidence bundle.
    fn run_for_agent(&self, _agent: &str) -> Option<String> {
        None
    }

    /// Which run and agent sent a request, as the runs' `attribution_script`s say. Only
    /// runs that declare one take part; the caller falls back to the source address when
    /// none claims it.
    fn attribute_request(&self, _peer_ip: &str, _request: &mock::MockRequest) -> Attribution {
        Attribution::Unclaimed
    }

    /// Running runs of `agent` that answer requests from mock rules: more than one
    /// makes the source address ambiguous.
    fn mock_runs_for_agent(&self, _agent: &str) -> Vec<String> {
        Vec::new()
    }

    /// The mock decision for a request from `agent` in run `run_id` (its only running
    /// one when `None`); `None` when the run does not mock. Updates rule counters.
    fn mock_decision(
        &self,
        _agent: &str,
        _run_id: Option<&str>,
        _request: &mock::MockRequest,
    ) -> Option<(mock::MockMode, mock::MockDecision)> {
        None
    }

    /// Runs the run's `patch` rules over the upstream `reply` to `request` from `agent`
    /// (see `mock::patch_reply`). `None` when the run does not mock or no rule matched;
    /// `Some(Err)` when a rule failed. Updates rule counters.
    fn mock_patch(
        &self,
        _agent: &str,
        _run_id: Option<&str>,
        _request: &mock::MockRequest,
        _reply: &mock::UpstreamReply,
    ) -> Option<Result<(Vec<String>, mock::UpstreamReply), mock::PatchFailure>> {
        None
    }

    /// Reports an exchange the proxy carried for `agent`. Open `HttpRequest` /
    /// `HttpResponse` expectations of the agent's runs are evaluated against it; the
    /// ones it resolves are returned. Must not reserve or dispatch any agent work.
    fn observe_exchange(
        &self,
        _agent: &str,
        _exchange: expectations::ObservedExchange,
    ) -> Vec<expectations::ExpectationResult> {
        Vec::new()
    }

    /// Uploads an agent artifact
    fn upload_artifact(&self, name: &str, location: &str);

    /// Records an artifact that was uploaded and stored at the given URL path.
    fn record_artifact(&self, name: &str, url: &str);

    /// Uploads an agent log
    fn agent_log(&self, agent: String, file: String, log: String);

    /// Queues a scenario for testing; returns the new run_id
    fn execute_testing_scenario(&self, id: String) -> MoxidizeResult<String>;

    /// Queues a scenario for testing with a specific lab; returns the new run_id
    fn start_scenario_with_lab(&self, id: String, lab_id: Option<String>)
        -> MoxidizeResult<String>;

    /// Queues a scenario for testing with all labs; returns the run_ids
    fn start_scenario_all_labs(&self, id: String) -> MoxidizeResult<Vec<String>>;

    /// Start a run from a quick config: resolve scenario by ID or inline YAML, apply overrides, and start
    fn quick_run(&self, config: QuickRunConfig) -> MoxidizeResult<String>;

    /// Like `start_scenario_with_lab`, applying `profiles` after the scenario's defaults.
    fn start_scenario_with_profiles(
        &self,
        _id: String,
        _lab: Option<String>,
        _profiles: Vec<String>,
    ) -> MoxidizeResult<String> {
        Err(moxidize_core::err::MoxidizeError::Other(
            "profiles are not supported".to_string(),
        ))
    }

    /// Like `start_scenario_with_profiles`, with `requires_fresh_machine` ignored for this run.
    fn start_scenario_ignoring_fresh(
        &self,
        _id: String,
        _lab: Option<String>,
        _profiles: Vec<String>,
    ) -> MoxidizeResult<String> {
        Err(moxidize_core::err::MoxidizeError::Other(
            "ignore_fresh is not supported".to_string(),
        ))
    }

    /// The profiles the server offers, values of credential-like names masked.
    fn list_profiles(&self) -> Vec<moxidize_core::api::ProfileSummary> {
        Vec::new()
    }

    /// Stop a specific run by run_id
    fn stop_run(&self, run_id: &str) -> MoxidizeResult<()>;

    /// Records who started a run, for the stop permission check and the archive.
    fn set_run_owner(&self, _run_id: &str, _owner: &str) {}

    /// The user who started a run; `None` for runs started by a trigger.
    fn run_owner(&self, _run_id: &str) -> Option<String> {
        None
    }

    /// Remove a scenario from the queue (stops all active runs)
    fn stop_testing_scenario(&self) -> MoxidizeResult<()>;

    /// List active run IDs
    fn list_runs(&self) -> Vec<String>;

    /// Returns a brief summary (task counts + completion) for every active run.
    fn list_run_summaries(&self) -> Vec<RunSummary>;

    /// Number of tasks in a specific run
    fn total_tasks_in_run(&self, run_id: &str) -> u32;

    /// Creates a testing scenario based on a file
    fn create_testing_scenario(&self, id: String, scenario: &str) -> MoxidizeResult<()>;

    /// Gets a testing scenario: scenario created based on a file
    fn get_testing_scenario(&self, id: &str) -> MoxidizeResult<TestScenario>;

    /// Gets a scenario from a file
    fn get_scenario(&self, id: &str) -> MoxidizeResult<TestScenario>;

    /// List all testing scenarios with their base scenario and sync status
    fn list_testing_scenarios(&self) -> Vec<TestingScenarioSummary>;

    /// List all file scenarios
    fn list_scenarios(&self) -> Vec<ScenarioSummary>;

    /// Re-clones a testing scenario's content from its current base file scenario.
    fn resync_testing_scenario(&self, id: &str) -> MoxidizeResult<()>;
    /// List all known agents (registered, whether currently connected or not),
    /// with live connection status and last-seen timestamp.
    fn list_agents(&self) -> Vec<moxidize_core::api::agent::AgentStatus>;
    /// Sets a task as executed
    fn set_task_as_executed(&self, task: AgentTaskResult);

    fn agent_from_ip(&self, ip: &str) -> MoxidizeResult<ConnectAgent>;

    fn generate_report(&self, run_id: Option<&str>) -> MoxidizeResult<TestingReport>;

    /// Records software versions reported by a detector agent.
    fn report_agent_versions(
        &self,
        agent: &str,
        report: SoftwareVersionReport,
    ) -> MoxidizeResult<Vec<SoftwareVersion>>;

    /// Returns the next pending build task for a builder agent (if any).
    fn next_build_task_for_agent(&self, agent_id: &str) -> Option<BuildTask>;

    /// Registers a build result produced by a builder agent.
    fn register_build_result(&self, result: BuildResult);

    /// Returns true if the given agent has the Builder role.
    fn is_builder_agent(&self, agent_id: &str) -> bool;

    /// Records that an agent is alive (called on any inbound message).
    fn record_agent_heartbeat(&self, agent_id: &str);

    /// Reload YAML scenario files from the `scenarios/` directory without restarting.
    fn reload_file_scenarios(&self) -> MoxidizeResult<moxidize_core::api::ReloadOutcome>;

    /// Update the VM pool status for a VmSpawner agent based on its status report.
    fn update_vm_pool(&self, spawner_id: &str, report: VmStatusReport);

    /// Returns the next VM that needs deprovisioning, if any.
    fn next_deprovision_for_spawner(
        &self,
        spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmDeprovisionRequest>;

    /// Returns the next VM that needs restoring to a snapshot, if any.
    fn next_restore_for_spawner(
        &self,
        spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmRestoreRequest>;

    /// Returns true if the given agent is a VmSpawner.
    fn is_vm_spawner(&self, agent_id: &str) -> bool;

    /// Returns true if the agent currently has a task reserved (i.e. is executing).
    fn agent_has_reserved_task(&self, agent_id: &str) -> bool;

    /// Returns IDs of RunExecutor agents that are connected but have no reserved task.
    fn get_idle_executor_agent_ids(&self) -> Vec<String>;

    /// Returns full ConnectAgent info for all currently connected agents.
    fn list_agent_info(&self) -> Vec<moxidize_core::api::agent::ConnectAgent>;

    /// Returns a brief summary (task counts) for a specific run, or None if not found.
    fn get_run_summary(&self, run_id: &str) -> Option<RunSummary>;

    /// Returns per-task detail for all tasks in a run, or None if the run is not found.
    fn get_run_tasks(&self, run_id: &str) -> Option<RunTasksResponse>;

    /// Returns a snapshot of the current database state for read-only use (e.g. metrics).
    fn db_snapshot(&self) -> crate::repository::memory::Database;
}

pub use moxidize_core::api::run::RunSummary;

/// Per-task detail for `GET /_user/runs/{run_id}/tasks`.
#[derive(Debug, serde::Serialize)]
pub struct TaskDetail {
    pub id: u32,
    pub scene_id: u32,
    pub scene_name: String,
    /// `u32::MAX` when this is a before/after preparation task.
    pub phase_index: u32,
    pub action: String,
    pub critical: bool,
    pub is_preparation: bool,
    /// "pending" | "dispatched" | "pass" | "fail"
    pub state: String,
    pub results: Vec<moxidize_core::api::TaskAgentResult>,
}

#[derive(Debug, serde::Serialize)]
pub struct RunTasksResponse {
    pub run_id: String,
    pub scenario: String,
    pub run_state: crate::repository::memory::RunState,
    pub tasks: Vec<TaskDetail>,
}
