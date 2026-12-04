use std::{
    io::Write,
    path::{Path, PathBuf},
};

use moxidize_core::{
    action::CustomAction,
    api::agent::{AgentRole, RoleRuntimeConfig},
    parameters::ScenarioParameters,
    tasks::{AgentTask, NO_PHASE_INDEX},
    variables::{ScenarioVariables, TestVariables},
};
use serde::{Deserialize, Serialize};

use crate::common::{now_milliseconds, AgentTaskInternal};

const STATE_FILE: &str = "./state.db";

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
/// Uninstall (phase N+2). `scene_id` and `run_id` are the identity; unlike
/// `phase_index`, changing either means the scene genuinely ended (the same
/// scene id in a new run is a new scene, so installs cannot leak between runs).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneExecutionKey {
    pub scene_id: u32,
    #[serde(default)]
    pub run_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedInstaller {
    pub installer: String,
    /// Package name (Linux); lets a later upgrade recognise what it replaces.
    #[serde(default)]
    pub package: Option<String>,
    /// Arguments to uninstall a Windows `.exe` installer.
    #[serde(default)]
    pub uninstall_args: Option<Vec<String>>,
}

impl From<&str> for TrackedInstaller {
    fn from(installer: &str) -> Self {
        Self::new(installer)
    }
}

impl TrackedInstaller {
    pub fn new(installer: impl Into<String>) -> Self {
        Self {
            installer: installer.into(),
            package: None,
            uninstall_args: None,
        }
    }

    /// Last path component of the installer location, for `$replaces` matching.
    pub fn file_name(&self) -> &str {
        file_name_of(&self.installer)
    }

    fn is_windows_installer(&self) -> bool {
        let lower = self.file_name().to_lowercase();
        lower.ends_with(".msi") || lower.ends_with(".exe")
    }
}

fn file_name_of(location: &str) -> &str {
    location.rsplit(['/', '\\']).next().unwrap_or(location)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SceneExecutionState {
    pub key: SceneExecutionKey,
    pub installers: Vec<TrackedInstaller>,
    pub managed_files: Vec<PathBuf>,
    /// The scene keeps its installers when it ends (see `RetainedInstalls`).
    #[serde(default)]
    pub retain: bool,
}

/// Installers kept past the end of their scene, owned by the run that made them.
/// Uninstalled when that run ends (`CleanTask`) or another run reaches the agent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedInstalls {
    pub run_id: String,
    pub installers: Vec<TrackedInstaller>,
}

impl SceneExecutionState {
    fn new(key: SceneExecutionKey) -> Self {
        Self {
            key,
            installers: Vec::new(),
            managed_files: Vec::new(),
            retain: false,
        }
    }
}

/// A network disruption that has been applied and not yet undone. Kept on disk so an
/// agent that restarts (or is killed) mid-disruption can put the network back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActiveDisruption {
    pub interface: Option<String>,
    pub mode: moxidize_core::action::network::NetworkMode,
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
    /// Installs kept by scenes that retain them, awaiting the end of their run.
    #[serde(default)]
    pub retained: Option<RetainedInstalls>,
    /// Network disruptions applied and not yet undone.
    #[serde(default)]
    pub active_disruptions: Vec<ActiveDisruption>,
    /// Dirty flag — set when any field changes; cleared after `save()`.
    /// Not persisted; always starts `false` on load.
    #[serde(skip)]
    pub needs_save: bool,
    /// Where this database was loaded from and is saved to. Empty means `STATE_FILE`.
    #[serde(skip)]
    path: PathBuf,
}

/// Replaces `path` with `bytes` in one rename, so a crash or a full disk mid-write
/// leaves the previous file instead of a truncated one.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = path.as_os_str().to_owned();
    tmp_name.push(".tmp");
    let tmp = PathBuf::from(tmp_name);
    let result = std::fs::File::create(&tmp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

impl Database {
    pub fn load() -> Database {
        Self::load_from(Path::new(STATE_FILE))
    }

    /// A missing file is a fresh agent. A file that does not parse is copied aside
    /// before the agent starts over, so what it held can still be recovered by hand.
    pub fn load_from(path: &Path) -> Database {
        let mut database = match std::fs::read_to_string(path) {
            Err(_) => Database::default(),
            Ok(content) => serde_json::from_str(&content).unwrap_or_else(|e| {
                let mut backup_name = path.as_os_str().to_owned();
                backup_name.push(format!(".corrupt-{}", now_milliseconds()));
                log::error!(
                    "Cannot parse '{}': {e}. Keeping a copy at '{}' and starting fresh.",
                    path.display(),
                    PathBuf::from(&backup_name).display()
                );
                if let Err(copy_error) = std::fs::copy(path, &backup_name) {
                    log::error!("Cannot copy '{}': {copy_error}", path.display());
                }
                Database::default()
            }),
        };
        database.path = path.to_path_buf();
        database
    }

    /// Writes the database to disk. A failure is logged and the database stays dirty,
    /// so the next flush tries again.
    pub fn save(&mut self) {
        let path = if self.path.as_os_str().is_empty() {
            Path::new(STATE_FILE)
        } else {
            self.path.as_path()
        };
        let result = serde_json::to_vec(&*self)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomically(path, &bytes));
        match result {
            Ok(()) => self.needs_save = false,
            Err(e) => log::error!("Cannot save '{}': {e}", path.display()),
        }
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
            reboot_requested: false,
            outputs: Default::default(),
            attempts: 0,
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
        let mut state = SceneExecutionState::new(next);
        state.retain = task.retain_installs;
        self.phase_execution = Some(state);
        self.needs_save = true;
    }

    /// Moves the installers of an ended scene into `retained`, to outlive it.
    /// Installers already retained for another run are handed back to be
    /// uninstalled, since only one run's installs are kept at a time.
    #[must_use]
    pub fn retain_installers(
        &mut self,
        run_id: &str,
        installers: Vec<TrackedInstaller>,
    ) -> Vec<TrackedInstaller> {
        let mut stale = Vec::new();
        let mut kept = match self.retained.take() {
            Some(prev) if prev.run_id == run_id => prev.installers,
            Some(prev) => {
                stale = prev.installers;
                Vec::new()
            }
            None => Vec::new(),
        };
        for tracked in installers {
            if !kept.contains(&tracked) {
                kept.push(tracked);
            }
        }
        if !kept.is_empty() {
            self.retained = Some(RetainedInstalls {
                run_id: run_id.to_string(),
                installers: kept,
            });
        }
        // Critical: the uninstall duty must survive a crash.
        self.save();
        stale
    }

    pub fn record_disruption(&mut self, disruption: ActiveDisruption) {
        if !self.active_disruptions.contains(&disruption) {
            self.active_disruptions.push(disruption);
            self.save();
        }
    }

    pub fn clear_disruption(&mut self, disruption: &ActiveDisruption) {
        let before = self.active_disruptions.len();
        self.active_disruptions.retain(|d| d != disruption);
        if self.active_disruptions.len() != before {
            self.save();
        }
    }

    /// The disruptions still applied, leaving none recorded.
    pub fn take_disruptions(&mut self) -> Vec<ActiveDisruption> {
        let taken = std::mem::take(&mut self.active_disruptions);
        if !taken.is_empty() {
            self.save();
        }
        taken
    }

    /// Takes the retained installers when they belong to a run other than
    /// `current_run` (`None` takes them whatever the run, for `CleanTask`).
    pub fn take_retained(&mut self, current_run: Option<&str>) -> Vec<TrackedInstaller> {
        match &self.retained {
            Some(r) if current_run.is_none_or(|run| run != r.run_id) => {}
            _ => return Vec::new(),
        }
        let retained = self.retained.take().map(|r| r.installers);
        self.save();
        retained.unwrap_or_default()
    }

    pub fn take_scene_execution(&mut self) -> Option<SceneExecutionState> {
        let scene_execution = self.phase_execution.take();
        self.needs_save = true;
        scene_execution
    }

    pub fn record_installer(&mut self, installer: TrackedInstaller) {
        let Some(scene_execution) = self.phase_execution.as_mut() else {
            return;
        };
        if scene_execution
            .installers
            .iter()
            .any(|tracked| tracked.installer == installer.installer)
        {
            return;
        }
        scene_execution.installers.push(installer);
        self.needs_save = true;
    }

    /// Records an installer that supersedes earlier ones. The superseded
    /// entries (this scene's and the retained ones) are dropped without being
    /// uninstalled, since the new install replaced them. An entry is superseded
    /// when it has the same package, or its file name is in `replaces`; with
    /// neither a package nor `replaces` (Windows), every earlier `.msi`/`.exe`.
    pub fn record_upgrade(&mut self, installer: TrackedInstaller, replaces: &[String]) {
        let replaced = |old: &TrackedInstaller| {
            old.installer != installer.installer
                && (installer.package.is_some() && old.package == installer.package
                    || replaces.iter().any(|name| name == old.file_name())
                    || (installer.package.is_none()
                        && replaces.is_empty()
                        && old.is_windows_installer()))
        };
        if let Some(scene) = self.phase_execution.as_mut() {
            scene.installers.retain(|old| !replaced(old));
        }
        if let Some(retained) = self.retained.as_mut() {
            retained.installers.retain(|old| !replaced(old));
            if retained.installers.is_empty() {
                self.retained = None;
            }
        }
        self.record_installer(installer);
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
            run_id: task.run_id.clone(),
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
            per_machine: Default::default(),
            max_parallel: Default::default(),
            lane: Default::default(),
            machine_variables: Default::default(),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            retain_installs: false,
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
                key: SceneExecutionKey {
                    scene_id: 1,
                    run_id: "run".into(),
                },
                installers: vec![TrackedInstaller::new("installer.msi")],
                managed_files: vec![PathBuf::from("downloaded/file.txt")],
                retain: false,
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

    #[test]
    fn cleanup_when_same_scene_id_but_different_run() {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        let mut next = make_task(0, 0);
        next.run_id = "other-run".into();
        assert!(
            db.should_cleanup_before_task(&next),
            "a new run starting on the same scene id must not inherit the old installs"
        );
    }

    #[test]
    fn old_scene_key_without_run_id_deserializes() {
        let key: SceneExecutionKey = serde_json::from_str(r#"{"scene_id":3}"#).unwrap();
        assert_eq!(key.run_id, "");
    }

    // ── retained installs ─────────────────────────────────────────────────────

    fn installer(name: &str) -> TrackedInstaller {
        TrackedInstaller::new(name)
    }

    #[test]
    fn begin_scene_copies_retain_flag_from_task() {
        let mut db = Database::default();
        let mut task = make_task(0, 0);
        task.retain_installs = true;
        db.begin_scene_for_task(&task);
        assert!(db.phase_execution.as_ref().unwrap().retain);
        db.begin_scene_for_task(&make_task(1, 0));
        assert!(!db.phase_execution.as_ref().unwrap().retain);
    }

    #[test]
    fn retained_installers_survive_a_scene_change_and_go_on_a_run_switch() {
        let mut db = Database::default();
        assert!(db
            .retain_installers("run", vec![installer("a.msi"), installer("a.msi")])
            .is_empty());
        // Same run: nothing to uninstall, the next scene's installs join them.
        assert!(db.take_retained(Some("run")).is_empty());
        assert!(db
            .retain_installers("run", vec![installer("b.msi")])
            .is_empty());
        assert_eq!(db.retained.as_ref().unwrap().installers.len(), 2);
        // Another run reaches the agent: everything retained is handed back.
        let gone = db.take_retained(Some("other-run"));
        assert_eq!(gone, vec![installer("a.msi"), installer("b.msi")]);
        assert!(db.retained.is_none());
    }

    #[test]
    fn retained_installers_are_returned_on_clean_task() {
        let mut db = Database::default();
        let _ = db.retain_installers("run", vec![installer("a.msi")]);
        assert_eq!(db.take_retained(None), vec![installer("a.msi")]);
        assert!(db.take_retained(None).is_empty());
    }

    #[test]
    fn retaining_for_a_new_run_hands_back_the_previous_runs_installs() {
        let mut db = Database::default();
        let _ = db.retain_installers("run-1", vec![installer("a.msi")]);
        let stale = db.retain_installers("run-2", vec![installer("b.msi")]);
        assert_eq!(stale, vec![installer("a.msi")]);
        let kept = db.retained.as_ref().unwrap();
        assert_eq!(kept.run_id, "run-2");
        assert_eq!(kept.installers, vec![installer("b.msi")]);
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

    // ── upgrades ──────────────────────────────────────────────────────────────

    fn pkg(name: &str, package: &str) -> TrackedInstaller {
        TrackedInstaller {
            package: Some(package.into()),
            ..installer(name)
        }
    }

    fn db_in_scene() -> Database {
        let mut db = Database::default();
        db.begin_scene_for_task(&make_task(0, 0));
        db
    }

    fn names(list: &[TrackedInstaller]) -> Vec<&str> {
        list.iter().map(|t| t.installer.as_str()).collect()
    }

    #[test]
    fn old_tracked_installer_without_new_fields_deserializes() {
        let t: TrackedInstaller = serde_json::from_str(r#"{"installer":"a.msi"}"#).unwrap();
        assert_eq!(t, installer("a.msi"));
    }

    #[test]
    fn upgrade_replaces_same_package_in_scene_and_retained() {
        let mut db = db_in_scene();
        db.retained = Some(RetainedInstalls {
            run_id: "run".into(),
            installers: vec![pkg("old1.rpm", "myapp"), pkg("other.rpm", "other")],
        });
        db.record_installer(pkg("old2.rpm", "myapp"));
        db.record_installer(pkg("keep.rpm", "tool"));
        db.record_upgrade(pkg("new.rpm", "myapp"), &[]);
        let scene = db.phase_execution.as_ref().unwrap();
        assert_eq!(names(&scene.installers), ["keep.rpm", "new.rpm"]);
        assert_eq!(
            names(&db.retained.as_ref().unwrap().installers),
            ["other.rpm"]
        );
    }

    #[test]
    fn upgrade_replaces_listed_file_names_only() {
        let mut db = db_in_scene();
        db.record_installer(installer("https://store/dir/a.msi"));
        db.record_installer(installer("b.exe"));
        let mut new = installer("c.msi");
        new.package = None;
        db.record_upgrade(new, &["a.msi".to_string()]);
        let scene = db.phase_execution.as_ref().unwrap();
        assert_eq!(names(&scene.installers), ["b.exe", "c.msi"]);
    }

    #[test]
    fn windows_upgrade_without_replaces_drops_all_earlier_installers() {
        let mut db = db_in_scene();
        db.retained = Some(RetainedInstalls {
            run_id: "run".into(),
            installers: vec![installer("a.msi")],
        });
        db.record_installer(installer("b.exe"));
        db.record_installer(installer("tool.sh"));
        db.record_upgrade(installer("c.msi"), &[]);
        let scene = db.phase_execution.as_ref().unwrap();
        assert_eq!(names(&scene.installers), ["tool.sh", "c.msi"]);
        assert!(db.retained.is_none());
    }

    #[test]
    fn replaced_entries_are_not_returned_for_uninstall() {
        let mut db = db_in_scene();
        db.record_installer(pkg("old.rpm", "myapp"));
        db.record_upgrade(pkg("new.rpm", "myapp"), &[]);
        let scene = db.take_scene_execution().unwrap();
        assert_eq!(names(&scene.installers), ["new.rpm"]);
        assert!(db.take_retained(None).is_empty());
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    fn temp_state_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-agent-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("state.db")
    }

    fn names_in(path: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn should_remember_an_active_disruption_across_a_restart_until_it_is_cleared() {
        use moxidize_core::action::network::NetworkMode;
        let path = temp_state_file("disruption");
        let disruption = ActiveDisruption {
            interface: Some("eth0".into()),
            mode: NetworkMode::Firewall,
        };
        let mut database = Database::load_from(&path);
        database.record_disruption(disruption.clone());
        database.record_disruption(disruption.clone());
        assert_eq!(database.active_disruptions.len(), 1, "recorded once");

        let mut restarted = Database::load_from(&path);
        assert_eq!(restarted.active_disruptions, vec![disruption.clone()]);
        restarted.clear_disruption(&disruption);
        assert!(Database::load_from(&path).active_disruptions.is_empty());
    }

    #[test]
    fn should_keep_a_copy_of_a_corrupt_state_file_when_loading() {
        let path = temp_state_file("corrupt");
        std::fs::write(&path, b"{ not json").unwrap();

        let database = Database::load_from(&path);

        assert!(database.current_task.is_none());
        assert!(names_in(&path)
            .iter()
            .any(|name| name.starts_with("state.db.corrupt-")));
    }

    #[test]
    fn should_save_state_through_a_temp_file_and_round_trip() {
        let path = temp_state_file("round-trip");
        let mut database = Database::load_from(&path);
        database.current_run_id = "run-7".into();

        database.save();

        assert_eq!(Database::load_from(&path).current_run_id, "run-7");
        assert!(!names_in(&path).iter().any(|name| name.ends_with(".tmp")));
    }
}
