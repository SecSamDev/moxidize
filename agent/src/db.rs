use std::path::PathBuf;

use moxidize_core::{api::agent::{AgentRole, RoleRuntimeConfig}, action::CustomAction, parameters::ScenarioParameters, tasks::{AgentTask, NO_PHASE_INDEX}, variables::{ScenarioVariables, TestVariables}};
use serde::{Deserialize, Serialize};

use crate::common::AgentTaskInternal;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentRegistrationInfo {
    #[serde(default)]
    pub role: Option<AgentRole>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseExecutionKey {
    pub scene_id: u32,
    pub phase_index: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedInstaller {
    pub installer: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhaseExecutionState {
    pub key: PhaseExecutionKey,
    pub installers: Vec<TrackedInstaller>,
    pub managed_files: Vec<PathBuf>,
}

impl PhaseExecutionState {
    fn new(key: PhaseExecutionKey) -> Self {
        Self {
            key,
            installers: Vec::new(),
            managed_files: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Database {
    pub current_task : Option<AgentTaskInternal>,
    pub phase_execution: Option<PhaseExecutionState>,
    pub parameters : ScenarioParameters,
    pub commands : Vec<CustomAction>,
    pub g_variables : ScenarioVariables,
    pub variables : TestVariables,
    pub role_config: RoleRuntimeConfig,
    pub registration: AgentRegistrationInfo,
}

impl Database {
    pub fn load() -> Database {
        let content = std::fs::read_to_string("./state.db").unwrap_or_default();
        let database : Database = serde_json::from_str(&content).unwrap_or_default();
        database
    }
    pub fn save(&self) {
        let database = serde_json::to_string(&self).unwrap_or_default();
        std::fs::write("./state.db", database.as_bytes()).unwrap_or_default();
    }
    pub fn get_current_task(&self) -> Option<&AgentTaskInternal> {
        self.current_task.as_ref()
    }
    pub fn update_current_task(&mut self, task : AgentTaskInternal) {
        self.current_task = Some(task);
        self.save();
    }
    pub fn set_current_task(&mut self, task: Option<AgentTask>) {
        self.current_task = task.map(|v| AgentTaskInternal {
            scene_id : v.scene_id,
            phase_index : v.phase_index,
            action : v.action,
            agent : v.agent,
            end : None,
            id : v.id,
            limit : v.limit,
            parameters : v.parameters,
            result : None,
            start : 0
        });
        self.save();
    }
    pub fn set_global_parameters(&mut self, params : ScenarioParameters) {
        self.parameters = params;
        self.save();
    }
    pub fn get_global_parameters(&self) -> &ScenarioParameters {
        &self.parameters
    }
    pub fn set_global_variables(&mut self, params : ScenarioVariables) {
        self.variables = (&params).into();
        self.g_variables = params;
        self.save();
    }
    pub fn get_global_variables(&self) -> &ScenarioVariables {
        &self.g_variables
    }
    pub fn get_variables(&self) -> &TestVariables {
        &self.variables
    }
    pub fn set_commands(&mut self, commands: Vec<CustomAction>) {
        self.commands = commands;
        self.save();
    }
    pub fn get_commands(&self) -> &[CustomAction] {
        &self.commands
    }
    pub fn set_role_config(&mut self, config: RoleRuntimeConfig) {
        self.role_config = config;
        self.save();
    }
    pub fn get_role_config(&self) -> &RoleRuntimeConfig {
        &self.role_config
    }
    pub fn get_registration(&self) -> &AgentRegistrationInfo {
        &self.registration
    }
    pub fn clean_current_task(&mut self) {
        self.current_task = None;
        self.save();
    }

    pub fn has_active_phase_execution(&self) -> bool {
        self.phase_execution.is_some()
    }

    pub fn should_cleanup_before_task(&self, task: &AgentTask) -> bool {
        match (&self.phase_execution, Self::phase_key_for_task(task)) {
            (Some(active), Some(next)) => active.key != next,
            (Some(_), None) => true,
            _ => false,
        }
    }

    pub fn begin_phase_for_task(&mut self, task: &AgentTask) {
        let Some(next) = Self::phase_key_for_task(task) else {
            return;
        };
        if self.phase_execution.as_ref().map(|state| &state.key) == Some(&next) {
            return;
        }
        self.phase_execution = Some(PhaseExecutionState::new(next));
        self.save();
    }

    pub fn take_phase_execution(&mut self) -> Option<PhaseExecutionState> {
        let phase_execution = self.phase_execution.take();
        self.save();
        phase_execution
    }

    pub fn record_installer(&mut self, installer: String) {
        let Some(phase_execution) = self.phase_execution.as_mut() else {
            return;
        };
        if phase_execution.installers.iter().any(|tracked| tracked.installer == installer) {
            return;
        }
        phase_execution.installers.push(TrackedInstaller { installer });
        self.save();
    }

    pub fn record_managed_file(&mut self, path: PathBuf) {
        let Some(phase_execution) = self.phase_execution.as_mut() else {
            return;
        };
        if phase_execution.managed_files.iter().any(|tracked| tracked == &path) {
            return;
        }
        phase_execution.managed_files.push(path);
        self.save();
    }

    fn phase_key_for_task(task: &AgentTask) -> Option<PhaseExecutionKey> {
        if task.phase_index == NO_PHASE_INDEX {
            return None;
        }
        Some(PhaseExecutionKey {
            scene_id: task.scene_id,
            phase_index: task.phase_index,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_roundtrip_phase_execution() {
        let db = Database {
            phase_execution: Some(PhaseExecutionState {
                key: PhaseExecutionKey {
                    scene_id: 1,
                    phase_index: 2,
                },
                installers: vec![TrackedInstaller {
                    installer: "installer.msi".to_string(),
                }],
                managed_files: vec![PathBuf::from("downloaded/file.txt")],
            }),
            ..Default::default()
        };
        let raw = serde_json::to_string(&db).unwrap();
        let restored: Database = serde_json::from_str(&raw).unwrap();
        let phase_execution = restored.phase_execution.unwrap();
        assert_eq!(phase_execution.key.scene_id, 1);
        assert_eq!(phase_execution.key.phase_index, 2);
        assert_eq!(phase_execution.installers[0].installer, "installer.msi");
        assert_eq!(phase_execution.managed_files[0], PathBuf::from("downloaded/file.txt"));
    }
}