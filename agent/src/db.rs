use std::path::PathBuf;

use moxidize_core::{
    action::CustomAction,
    api::agent::{AgentRole, RoleRuntimeConfig},
    parameters::ScenarioParameters,
    tasks::{AgentTask, NO_PHASE_INDEX},
    variables::{ScenarioVariables, TestVariables},
};
use serde::{Deserialize, Serialize};

use crate::common::AgentTaskInternal;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentRegistrationInfo {
    #[serde(default)]
    pub role: Option<AgentRole>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Tracked installers/managed files are scoped to the whole scene, not the
/// individual phase within it — a phase change alone must not tear down
/// software an earlier phase in the *same* scene installed, since a common
/// scenario shape is exactly Install (phase N) -> verify (phase N+1) ->
/// Uninstall (phase N+2). Only `scene_id` is part of the identity; unlike
/// `phase_index`, changing it means the scene genuinely ended.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneExecutionKey {
    pub scene_id: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedInstaller {
    pub installer: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SceneExecutionState {
    pub key: SceneExecutionKey,
    pub installers: Vec<TrackedInstaller>,
    pub managed_files: Vec<PathBuf>,
}

impl SceneExecutionState {
    fn new(key: SceneExecutionKey) -> Self {
        Self {
            key,
            installers: Vec::new(),
            managed_files: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Database {
    pub current_task: Option<AgentTaskInternal>,
    // Field name kept as `phase_execution` (not renamed to match `SceneExecutionState`)
    // so existing on-disk `state.db` files from before the scene-scoping change still
    // deserialize instead of silently discarding all persisted state on upgrade.
    pub phase_execution: Option<SceneExecutionState>,
    pub parameters: ScenarioParameters,
    pub commands: Vec<CustomAction>,
    pub g_variables: ScenarioVariables,
    pub variables: TestVariables,
    pub role_config: RoleRuntimeConfig,
    pub registration: AgentRegistrationInfo,
    /// Run ID of the most recently received task; used to detect run switches.
    #[serde(default)]
    pub current_run_id: String,
    /// Env var names set by SetEnvVar/SetAppEnvVars for the current run.
    /// Cleared when the agent switches to a different run.
    #[serde(default)]
    pub managed_env_vars: Vec<String>,
    /// Dirty flag — set when any field changes; cleared after `save()`.
    /// Not persisted; always starts `false` on load.
    #[serde(skip)]
    pub needs_save: bool,
}

impl Database {
    pub fn load() -> Database {
        let content = std::fs::read_to_string("./state.db").unwrap_or_default();
        let database: Database = serde_json::from_str(&content).unwrap_or_default();
        database
    }
    pub fn save(&mut self) {
        let database = serde_json::to_string(&self).unwrap_or_default();
        std::fs::write("./state.db", database.as_bytes()).unwrap_or_default();
        self.needs_save = false;
    }
    /// Write to disk only if the dirty flag is set since the last `save()`.
    pub fn flush_if_dirty(&mut self) {
        if self.needs_save {
            self.save();
        }
    }
    pub fn get_current_task(&self) -> Option<&AgentTaskInternal> {
        self.current_task.as_ref()
    }
    pub fn update_current_task(&mut self, task: AgentTaskInternal) {
        self.current_task = Some(task);
        self.needs_save = true;
    }
    pub fn set_current_task(&mut self, task: Option<AgentTask>) {
        self.current_task = task.map(|v| AgentTaskInternal {
            scene_id: v.scene_id,
            phase_index: v.phase_index,
            action: v.action,
            agent: v.agent,
            end: None,
            id: v.id,
            limit: v.limit,
            parameters: v.parameters,
            result: None,
            start: 0,
            trace_id: v.trace_id,
            run_id: v.run_id,
        });
        // Critical: persist before executing so a crash doesn't re-request the same task.
        self.save();
    }
    pub fn set_global_parameters(&mut self, params: ScenarioParameters) {
        self.parameters = params;
        self.needs_save = true;
    }
    pub fn get_global_parameters(&self) -> &ScenarioParameters {
        &self.parameters
    }
    pub fn set_global_variables(&mut self, params: ScenarioVariables) {
        self.variables = (&params).into();
        self.g_variables = params;
        self.needs_save = true;
    }
    pub fn get_global_variables(&self) -> &ScenarioVariables {
        &self.g_variables
    }
    pub fn get_variables(&self) -> &TestVariables {
        &self.variables
    }
    pub fn set_commands(&mut self, commands: Vec<CustomAction>) {
        self.commands = commands;
        self.needs_save = true;
    }
    pub fn get_commands(&self) -> &[CustomAction] {
        &self.commands
    }
    pub fn set_role_config(&mut self, config: RoleRuntimeConfig) {
        self.role_config = config;
        self.needs_save = true;
    }
    pub fn get_role_config(&self) -> &RoleRuntimeConfig {
        &self.role_config
    }
    pub fn get_registration(&self) -> &AgentRegistrationInfo {
        &self.registration
    }

    pub fn current_run_id(&self) -> &str {
        &self.current_run_id
    }

    pub fn set_current_run_id(&mut self, run_id: String) {
        self.current_run_id = run_id;
        self.needs_save = true;
    }

    pub fn managed_env_vars(&self) -> &[String] {
        &self.managed_env_vars
    }

    pub fn add_managed_env_var(&mut self, name: String) {
        if !self.managed_env_vars.contains(&name) {
            self.managed_env_vars.push(name);
        }
    }

    pub fn clear_managed_env_vars(&mut self) {
        self.managed_env_vars.clear();
        // Critical: persist immediately so env cleanup survives a crash.
        self.save();
    }
    pub fn clean_current_task(&mut self) {
        self.current_task = None;
        // Critical: persist before returning so the task isn't re-executed on restart.
        self.save();
    }

    pub fn has_active_scene_execution(&self) -> bool {
        self.phase_execution.is_some()
    }

    pub fn should_cleanup_before_task(&self, task: &AgentTask) -> bool {
        match (&self.phase_execution, Self::scene_key_for_task(task)) {
            (Some(active), Some(next)) => active.key != next,
            (Some(_), None) => true,
            _ => false,
        }
    }

    pub fn begin_scene_for_task(&mut self, task: &AgentTask) {
        let Some(next) = Self::scene_key_for_task(task) else {
            return;
        };
        if self.phase_execution.as_ref().map(|state| &state.key) == Some(&next) {
            return;
        }
        self.phase_execution = Some(SceneExecutionState::new(next));
        self.needs_save = true;
    }

    pub fn take_scene_execution(&mut self) -> Option<SceneExecutionState> {
        let scene_execution = self.phase_execution.take();
        self.needs_save = true;
        scene_execution
    }

    pub fn record_installer(&mut self, installer: String) {
        let Some(scene_execution) = self.phase_execution.as_mut() else {
            return;
        };
        if scene_execution
            .installers
            .iter()
            .any(|tracked| tracked.installer == installer)
        {
            return;
        }
        scene_execution
            .installers
            .push(TrackedInstaller { installer });
        self.needs_save = true;
    }

    pub fn record_managed_file(&mut self, path: PathBuf) {
        let Some(scene_execution) = self.phase_execution.as_mut() else {
            return;
        };
        if scene_execution
            .managed_files
            .iter()
            .any(|tracked| tracked == &path)
        {
            return;
        }
        scene_execution.managed_files.push(path);
        self.needs_save = true;
    }

    /// `None` opts a task out of scene tracking entirely (its own past
    /// behavior, preserved): a task with no phase index triggers cleanup of
    /// whatever scene was active, the same as a genuine scene change would.
    fn scene_key_for_task(task: &AgentTask) -> Option<SceneExecutionKey> {
        if task.phase_index == NO_PHASE_INDEX {
            return None;
        }
        Some(SceneExecutionKey {
            scene_id: task.scene_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::api::agent::AgentRole;
    use moxidize_core::scenario::SceneExecutionStrategy;
    use moxidize_core::{
        action::TestActionType,
        parameters::TestParameters,
        tasks::{AgentTask, TaskState, NO_PHASE_INDEX},
    };

    fn make_task(scene_id: u32, phase_index: u32) -> AgentTask {
        AgentTask {
            id: 1,
            run_id: "run".into(),
            trace_id: String::new(),
            scene_id,
            phase_index,
            agent: String::new(),
            limit: 1000,
            preparation: false,
            required_role: AgentRole::RunExecutor,
            required_os: None,
            required_agent_id: None,
            binding_key: String::new(),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            action: TestActionType::Wait,
            parameters: TestParameters::new(),
            scenario_context: None,
            state: TaskState::Pending,
        }
    }

    #[test]
    fn should_roundtrip_phase_execution() {
        let db = Database {
            phase_execution: Some(SceneExecutionState {
                key: SceneExecutionKey { scene_id: 1 },
                installers: vec![TrackedInstaller {
                    installer: "installer.msi".to_string(),
                }],
                managed_files: vec![PathBuf::from("downloaded/file.txt")],
            }),
            ..Default::default()
        };
        let raw = serde_json::to_string(&db).unwrap();
        let restored: Database = serde_json::from_str(&raw).unwrap();
        let scene_execution = restored.phase_execution.unwrap();
        assert_eq!(scene_execution.key.scene_id, 1);
        assert_eq!(scene_execution.installers[0].installer, "installer.msi");
        assert_eq!(
            scene_execution.managed_files[0],
            PathBuf::from("downloaded/file.txt")
        );
    }

    // ── managed_env_vars ─────────────────────────────────────────────────────

    #[test]
    fn add_managed_env_var_deduplicates() {
        let mut db = Database::default();
        db.add_managed_env_var("PATH".into());
        db.add_managed_env_var("PATH".into());
        assert_eq!(db.managed_env_vars().len(), 1);
    }

    #[test]
    fn clear_managed_env_vars_empties_list() {
        let mut db = Database::default();
        db.add_managed_env_var("A".into());
        db.add_managed_env_var("B".into());
        db.clear_managed_env_vars();
        assert!(db.managed_env_vars().is_empty());
    }

    // ── should_cleanup_before_task ────────────────────────────────────────────

    #[test]
    fn no_cleanup_when_no_active_phase() {
        let db = Database::default();
        let task = make_task(0, 0);
        assert!(!db.should_cleanup_before_task(&task));
    }

    #[test]
    fn no_cleanup_when_same_phase_key() {
        let mut db = Database::default();
        let task = make_task(0, 1);
        db.begin_scene_for_task(&task);
        assert!(!db.should_cleanup_before_task(&task));
    }

    #[test]
    fn cleanup_when_different_scene() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        assert!(db.should_cleanup_before_task(&make_task(1, 0)));
    }

    #[test]
    fn no_cleanup_when_same_scene_different_phase_index() {
        // The core scene-scoping behavior: installing in phase 0 and moving to
        // phase 1 of the SAME scene must not trigger cleanup — an Install ->
        // ServiceIsRunning -> Uninstall flow across phases of one scene must
        // not have its install silently torn down before ServiceIsRunning runs.
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        assert!(!db.should_cleanup_before_task(&make_task(0, 1)));
    }

    #[test]
    fn cleanup_when_task_has_no_phase_index() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        assert!(db.should_cleanup_before_task(&make_task(0, NO_PHASE_INDEX)));
    }

    // ── begin_scene_for_task ──────────────────────────────────────────────────

    #[test]
    fn begin_scene_is_idempotent() {
        let mut db = Database::default();
        let task = make_task(0, 0);
        db.begin_scene_for_task(&task);
        db.record_installer("app.msi".into());
        db.begin_scene_for_task(&task); // same key — must not reset state
        let state = db.phase_execution.as_ref().unwrap();
        assert_eq!(
            state.installers.len(),
            1,
            "scene state must not be reset on repeated call"
        );
    }

    #[test]
    fn installers_persist_across_phase_change_within_same_scene() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        db.record_installer("app.msi".into());
        db.begin_scene_for_task(&make_task(0, 1)); // phase changed, scene did not
        let state = db.phase_execution.as_ref().unwrap();
        assert_eq!(
            state.installers.len(),
            1,
            "tracked installer must survive a phase change within the same scene"
        );
    }

    // ── record_installer / record_managed_file ────────────────────────────────

    #[test]
    fn record_installer_deduplicates() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        db.record_installer("app.msi".into());
        db.record_installer("app.msi".into());
        assert_eq!(db.phase_execution.as_ref().unwrap().installers.len(), 1);
    }

    #[test]
    fn record_managed_file_deduplicates() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        db.record_managed_file(PathBuf::from("file.txt"));
        db.record_managed_file(PathBuf::from("file.txt"));
        assert_eq!(db.phase_execution.as_ref().unwrap().managed_files.len(), 1);
    }
}
