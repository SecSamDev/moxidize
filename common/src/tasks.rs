use std::collections::BTreeMap;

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
    /// The variables of the environment this copy's machine matched (broadcast copies only),
    /// laid over the run's variables when the task is dispatched.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub machine_variables: BTreeMap<String, String>,
    /// The scene lets each machine of a fresh broadcast run on its own (`per_machine`).
    #[serde(default)]
    pub per_machine: bool,
    /// The scene's cap on machines running at once (`max_parallel`).
    #[serde(default)]
    pub max_parallel: Option<u32>,
    /// This copy is a machine's lane: it advances with that machine's own cursor, not the run's.
    /// Set when the task is cloned for its machine on a VM pool.
    #[serde(default)]
    pub lane: bool,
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
    /// The scene this task belongs to keeps its tracked installs when it ends.
    #[serde(default)]
    pub retain_installs: bool,
    pub action: TestActionType,
    pub parameters: TestParameters,
    /// Resolved scenario context for the run this task belongs to.
    /// Applied by the agent immediately on receipt so every task executes
    /// with the correct parameters regardless of which run it came from.
    #[serde(default)]
    pub scenario_context: Option<TaskScenarioContext>,
}

/// A value an action saved for the rest of the run. Always text, because `${name}` expansion
/// only substitutes text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutput {
    pub value: String,
    /// Never print or archive the value; only a fingerprint.
    #[serde(default)]
    pub secret: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentTaskResult {
    /// Values the action saved for later phases (`HttpCall` `capture`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, TaskOutput>,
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
 outputs: Default::default(),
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
