use crate::{
    action::{CustomAction, TestActionType},
    api::agent::{AgentRole, Os},
    err::MoxidizeError,
    parameters::{ScenarioParameters, TestParameters},
    scenario::{SceneExecutionStrategy, SceneMachineEnvironment},
    variables::ScenarioVariables,
};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum TaskState {
    #[default]
    Pending,
    Dispatched,
    Completed,
    Failed,
    TimedOut,
}

/// Resolved scenario context embedded in every dispatched task so the agent
/// has the correct parameters/variables/custom-actions for its run without
/// any additional round-trips.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskScenarioContext {
    pub parameters: ScenarioParameters,
    pub variables: ScenarioVariables,
    pub custom_actions: Vec<CustomAction>,
}

pub const NO_PHASE_INDEX: u32 = u32::MAX;

pub const fn default_phase_index() -> u32 {
    NO_PHASE_INDEX
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgentTask {
    pub id: u32,
    #[serde(default)]
    pub state: TaskState,
    #[serde(default)]
    pub run_id: String,
    /// Opaque trace identifier shared by all tasks in the same run.
    /// Carried from server scheduling through agent execution so log lines
    /// across both processes can be correlated without timestamp heuristics.
    #[serde(default)]
    pub trace_id: String,
    pub scene_id: u32,
    #[serde(default = "default_phase_index")]
    pub phase_index: u32,
    pub agent: String,
    pub limit: i64,
    pub preparation: bool,
    #[serde(default)]
    pub required_role: AgentRole,
    #[serde(default)]
    pub required_os: Option<Os>,
    #[serde(default)]
    pub required_agent_id: Option<String>,
    #[serde(default)]
    pub binding_key: String,
    #[serde(default)]
    pub execution_strategy: SceneExecutionStrategy,
    #[serde(default)]
    pub target_environments: Vec<SceneMachineEnvironment>,
    #[serde(default)]
    pub requires_fresh_machine: bool,
    /// If true, the run is aborted immediately when this task fails.
    #[serde(default)]
    pub critical: bool,
    /// A failure of this task is recorded (as "ignored") but does not fail the scene or
    /// the run. Set on scene-cleanup tasks: cleanup is best effort, and an action that
    /// finds nothing left to clean (an uninstall of what is already gone) is not a defect.
    #[serde(default)]
    pub ignore_failure: bool,
    pub action: TestActionType,
    pub parameters: TestParameters,
    /// Resolved scenario context for the run this task belongs to.
    /// Applied by the agent immediately on receipt so every task executes
    /// with the correct parameters regardless of which run it came from.
    #[serde(default)]
    pub scenario_context: Option<TaskScenarioContext>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentTaskResult {
    pub id: u32,
    #[serde(default)]
    pub run_id: String,
    pub scene_id: u32,
    #[serde(default = "default_phase_index")]
    pub phase_index: u32,
    pub agent: String,
    pub start: i64,
    pub end: i64,
    pub limit: i64,
    pub action: TestActionType,
    pub parameters: TestParameters,
    pub result: Result<(), MoxidizeError>,
}

impl From<AgentTask> for AgentTaskResult {
    fn from(v: AgentTask) -> Self {
        AgentTaskResult {
            scene_id: v.scene_id,
            phase_index: v.phase_index,
            id: v.id,
            run_id: v.run_id,
            action: v.action,
            agent: v.agent,
            end: 0,
            start: 0,
            limit: v.limit,
            parameters: v.parameters,
            result: Ok(()),
        }
    }
}
