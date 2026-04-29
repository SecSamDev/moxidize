use crate::{action::TestActionType, api::agent::{AgentRole, Os}, err::MoxidizeError, parameters::TestParameters, scenario::{SceneExecutionStrategy, SceneMachineEnvironment}};

use serde::{Serialize, Deserialize};

pub const NO_PHASE_INDEX: u32 = u32::MAX;

pub const fn default_phase_index() -> u32 {
    NO_PHASE_INDEX
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgentTask {
    pub id : u32,
    #[serde(default)]
    pub run_id : String,
    pub scene_id : u32,
    #[serde(default = "default_phase_index")]
    pub phase_index : u32,
    pub agent : String,
    pub limit : i64,
    pub preparation : bool,
    #[serde(default)]
    pub required_role : AgentRole,
    #[serde(default)]
    pub required_os : Option<Os>,
    #[serde(default)]
    pub required_agent_id : Option<String>,
    #[serde(default)]
    pub binding_key : String,
    #[serde(default)]
    pub execution_strategy : SceneExecutionStrategy,
    #[serde(default)]
    pub target_environments : Vec<SceneMachineEnvironment>,
    #[serde(default)]
    pub requires_fresh_machine : bool,
    pub action : TestActionType,
    pub parameters : TestParameters
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentTaskResult {
    pub id : u32,
    #[serde(default)]
    pub run_id : String,
    pub scene_id : u32,
    #[serde(default = "default_phase_index")]
    pub phase_index : u32,
    pub agent : String,
    pub start : i64,
    pub end : i64,
    pub limit : i64,
    pub action : TestActionType,
    pub parameters : TestParameters,
    pub result : Result<(), MoxidizeError>
}

impl From<AgentTask> for AgentTaskResult {
    fn from(v: AgentTask) -> Self {
        AgentTaskResult {
            scene_id : v.scene_id,
            phase_index : v.phase_index,
            id : v.id,
            run_id : v.run_id,
            action : v.action,
            agent : v.agent,
            end : 0,
            start : 0,
            limit : v.limit,
            parameters : v.parameters,
            result : Ok(())
        }
    }
}