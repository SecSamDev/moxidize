use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    sync::{Arc, Mutex, RwLock},
};

use moxidize_core::{
    api::agent::{ActiveVm, AgentRole, BuildTask, ConnectAgent, Os, SoftwareVersion},
    scenario::TestScenario,
    tasks::AgentTaskResult,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::domains::scenario::CalculatedScenario;

#[derive(Clone)]
pub struct MemoryRepository {
    pub db: Arc<Mutex<Database>>,
    pub scenarios: Arc<RwLock<Vec<TestScenario>>>,
}

impl MemoryRepository {
    pub fn new(db: &Arc<Mutex<Database>>, scenarios: &Arc<RwLock<Vec<TestScenario>>>) -> Self {
        Self {
            db: db.clone(),
            scenarios: scenarios.clone(),
        }
    }
}

impl super::Repository for MemoryRepository {
    fn db(&self) -> &Arc<Mutex<Database>> {
        &self.db
    }

    fn scenarios(&self) -> &Arc<RwLock<Vec<TestScenario>>> {
        &self.scenarios
    }
}

pub use moxidize_core::api::run::RunState;

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ActiveRun {
    pub run_id: String,
    /// Stable identifier shared by every task in this run.
    /// Embedded in each `AgentTask` so server and agent log lines can be
    /// correlated across process boundaries without timestamp heuristics.
    #[serde(default)]
    pub trace_id: String,
    pub scenario: CalculatedScenario,
    #[serde(default)]
    pub state: BTreeMap<String, AgentSceneState>,
    #[serde(default)]
    pub scene_agents: BTreeMap<String, String>,
    #[serde(default)]
    pub reserved_tasks: BTreeMap<u32, String>,
    #[serde(default)]
    pub pending_spawns: BTreeMap<u32, PendingSpawnRequest>,
    /// Set when this run was triggered by a version event.
    #[serde(default)]
    pub active_trigger_run: Option<QueuedTriggeredRun>,
    /// Names of build configs that have not yet completed.
    #[serde(default)]
    pub pending_build_names: Vec<String>,
    /// Scheduling priority — higher values are scheduled first.
    #[serde(default)]
    pub priority: u32,
    /// Millisecond timestamp when the run was created (used for build timeout).
    #[serde(default)]
    pub created_at: i64,
    /// Millisecond timestamp when the run transitioned to Completed/Failed/Aborted.
    #[serde(default)]
    pub completed_at: Option<i64>,
    /// Lifecycle state of the run.
    #[serde(default)]
    pub run_state: RunState,
    /// Per-run proxy target override. When set, takes precedence over the
    /// scenario-level `remote_server` field and the `REMOTE_SERVER` env var.
    #[serde(default)]
    pub remote_server_url: Option<String>,
    /// The scenario a quick run was copied from; its own name is a transient one.
    #[serde(default)]
    pub source_scenario: Option<String>,
    /// Profiles applied to the run (the scenario's defaults, then the ones the run named).
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Variable values the run got from its profiles and `--var`; credential-like names masked.
    #[serde(default)]
    pub profile_values: BTreeMap<String, String>,
    /// User who started the run; `None` when a version trigger did.
    #[serde(default)]
    pub started_by: Option<String>,
    /// Size of every log file when the run started: the run's share of a log is what
    /// was appended after that.
    #[serde(default)]
    pub log_start: BTreeMap<String, u64>,
    /// O(1) active-scene/phase lookup: all tasks that have not yet received a result,
    /// keyed as `(scene_id, phase_index, task_id)`. The minimum element gives the
    /// currently-active scene and phase without scanning `scenario.tasks`.
    /// Populated at run creation; entries are removed in `Database::set_task`.
    #[serde(default)]
    pub pending_queue: BTreeSet<(u32, u32, u32)>,
    /// When each server-evaluated task (`HttpRequest`/`HttpResponse` expectation) became
    /// active, i.e. when its timeout started counting. Keyed by task id.
    #[serde(default)]
    pub server_task_started: BTreeMap<u32, i64>,
    /// How each expectation concluded, with the capture sequence numbers it rests on.
    #[serde(default)]
    pub expectation_outcomes: BTreeMap<u32, crate::services::expectations::Outcome>,
    /// The run's evidence bundle has been written.
    #[serde(default)]
    pub archived: bool,
}

impl ActiveRun {
    /// Transition the run to a new state, enforcing valid state machine edges.
    ///
    /// Valid: `Running → Completed | Failed | Aborted`.
    /// All terminal states refuse further transitions.
    /// Returns `Err` (and logs a warning) when the transition is invalid.
    pub fn transition_state(&mut self, new: RunState) -> Result<(), &'static str> {
        let valid = matches!(
            (&self.run_state, &new),
            (RunState::Running, RunState::Completed)
                | (RunState::Running, RunState::Failed)
                | (RunState::Running, RunState::Aborted)
        );
        if valid {
            self.run_state = new;
            Ok(())
        } else {
            log::warn!(
                "Illegal RunState transition {:?} → {:?} ignored",
                self.run_state,
                new
            );
            Err("invalid state transition")
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct VmSpawnerState {
    pub spawner_id: String,
    pub max_capacity: u32,
    pub active_vms: Vec<ActiveVm>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ArtifactEntry {
    pub name: String,
    /// Download URL served by the server
    pub url: String,
    pub created_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Database {
    /// Currently connected agents keyed by SMBIOS UUID.
    pub agents: BTreeMap<String, ConnectAgent>,
    /// Persisted list of all registered agents keyed by SMBIOS UUID.
    #[serde(default)]
    pub registered_agents: BTreeMap<String, ConnectAgent>,
    /// Maps agent_id -> set of active run_ids for multi-run participation.
    #[serde(default)]
    pub agent_runs: BTreeMap<String, BTreeSet<String>>,
    /// Active concurrent runs keyed by run_id.
    #[serde(default)]
    pub runs: BTreeMap<String, ActiveRun>,
    pub scenarios: BTreeMap<String, TestScenario>,
    /// Provenance of each testing scenario: which file scenario it was cloned from
    /// and a content hash of that source at clone time, used to detect divergence.
    #[serde(default)]
    pub scenario_origins: BTreeMap<String, ScenarioOrigin>,
    #[serde(default)]
    pub software_versions: BTreeMap<String, BTreeMap<String, SoftwareVersion>>,
    #[serde(default)]
    pub last_version_report: BTreeMap<String, u64>,
    #[serde(default)]
    pub triggered_scenarios: Vec<TriggeredScenarioExecution>,
    #[serde(default)]
    pub pending_trigger_runs: Vec<QueuedTriggeredRun>,
    /// Artifacts produced by builder agents, keyed by artifact name.
    #[serde(default)]
    pub available_artifacts: BTreeMap<String, ArtifactEntry>,
    /// Build jobs waiting to be dispatched to builder agents.
    #[serde(default)]
    pub pending_builds: Vec<BuildTask>,
    /// Tracks the last time (ms since epoch) each agent sent any message.
    #[serde(default)]
    pub agent_last_seen: BTreeMap<String, i64>,
    /// VM pool tracked per VmSpawner agent.
    #[serde(default)]
    pub vm_pool: BTreeMap<String, VmSpawnerState>,
    /// VMs queued for deprovisioning: maps spawner_id → list of vm_ids
    #[serde(default)]
    pub pending_deprovisions: BTreeMap<String, VecDeque<String>>,
    /// VMs queued for snapshot restore: maps spawner_id → list of restore requests
    #[serde(default)]
    pub pending_restores: BTreeMap<String, VecDeque<moxidize_core::api::agent::VmRestoreRequest>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ScenarioOrigin {
    /// Name of the file scenario this testing scenario was cloned from.
    pub base: String,
    /// Hash of the base file scenario's content (with `name` cleared) at clone/resync time.
    pub base_hash: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TriggeredScenarioExecution {
    pub scenario: String,
    pub software: String,
    pub version: String,
    #[serde(default)]
    pub environments: Vec<String>,
    pub triggered_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct QueuedTriggeredRun {
    pub scenario: String,
    pub software: String,
    pub version: String,
    pub environment: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub required_os: Option<Os>,
    #[serde(default)]
    pub required_role: Option<AgentRole>,
    #[serde(default)]
    pub required_tags: Vec<String>,
    pub queued_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgentSceneState {
    pub last_task: Option<u32>,
    pub results: BTreeMap<u32, AgentTaskResult>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct PendingSpawnRequest {
    pub task_id: u32,
    pub spawn_task_id: u32,
    pub spawner_id: String,
    pub template_id: String,
    pub required_os: Option<Os>,
    pub created_at: i64,
}

const AGENTS_DOC: &str = "agents.json";
const REGISTERED_AGENTS_DOC: &str = "registered_agents.json";
const SCENARIOS_DOC: &str = "scenarios.json";
const RUNS_DOC: &str = "runs.json";
const VERSIONS_DOC: &str = "versions_triggers.json";
/// Single-file atomic snapshot. Written last after all split docs, and loaded
/// first on startup. Guarantees a consistent view even if a crash interrupts
/// the split-file writes.
const SNAPSHOT_DOC: &str = "snapshot.json";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct AgentsDocument {
    #[serde(default)]
    agents: BTreeMap<String, ConnectAgent>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct RegisteredAgentsDocument {
    #[serde(default)]
    registered_agents: BTreeMap<String, ConnectAgent>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct ScenariosDocument {
    #[serde(default)]
    scenarios: BTreeMap<String, TestScenario>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct RunsDocument {
    #[serde(default)]
    runs: BTreeMap<String, ActiveRun>,
    #[serde(default)]
    agent_runs: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    pending_trigger_runs: Vec<QueuedTriggeredRun>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct VersionsDocument {
    #[serde(default)]
    software_versions: BTreeMap<String, BTreeMap<String, SoftwareVersion>>,
    #[serde(default)]
    last_version_report: BTreeMap<String, u64>,
    #[serde(default)]
    triggered_scenarios: Vec<TriggeredScenarioExecution>,
}

fn read_json_document<T: DeserializeOwned + Default>(path: &Path) -> T {
    let content = match std::fs::read_to_string(path) {
        Ok(v) => v,
        Err(_) => return T::default(),
    };
    match serde_json::from_str(&content) {
        Ok(v) => v,
        Err(e) => {
            log::error!(
                "Failed to parse '{}': {}. Backing up corrupt file and starting fresh.",
                path.display(),
                e
            );
            let backup = path.with_extension("corrupt");
            let _ = std::fs::copy(path, &backup);
            T::default()
        }
    }
}

fn write_json_document<T: Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let serialized = match serde_json::to_vec_pretty(value) {
        Ok(v) => v,
        Err(_) => return,
    };
    let tmp_path = path.with_extension("tmp");
    // The database holds run parameters and agent data: owner-only.
    if crate::paths::write_private(&tmp_path, &serialized).is_err() {
        return;
    }
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if std::fs::rename(&tmp_path, path).is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

impl Database {
    pub fn load() -> Database {
        let split_dir = crate::paths::get().database_dir.as_path();

        // Prefer the atomic snapshot when it exists — it was written last after all
        // split files, so it always reflects a fully-consistent save.
        let snapshot_path = split_dir.join(SNAPSHOT_DOC);
        if snapshot_path.exists() {
            let db: Database = read_json_document(&snapshot_path);
            log::info!(
                "Loaded database from snapshot with scenarios={} and active_runs={}",
                db.scenarios.len(),
                db.runs.len()
            );
            return db;
        }

        let has_split_docs = split_dir.join(AGENTS_DOC).exists()
            || split_dir.join(REGISTERED_AGENTS_DOC).exists()
            || split_dir.join(SCENARIOS_DOC).exists()
            || split_dir.join(RUNS_DOC).exists()
            || split_dir.join(VERSIONS_DOC).exists();

        let mut database = if has_split_docs {
            let agents_doc: AgentsDocument = read_json_document(&split_dir.join(AGENTS_DOC));
            let registered_agents_doc: RegisteredAgentsDocument =
                read_json_document(&split_dir.join(REGISTERED_AGENTS_DOC));
            let scenarios_doc: ScenariosDocument =
                read_json_document(&split_dir.join(SCENARIOS_DOC));
            let runs_doc: RunsDocument = read_json_document(&split_dir.join(RUNS_DOC));
            let versions_doc: VersionsDocument = read_json_document(&split_dir.join(VERSIONS_DOC));
            Database {
                agents: agents_doc.agents,
                registered_agents: registered_agents_doc.registered_agents,
                agent_runs: runs_doc.agent_runs,
                runs: runs_doc.runs,
                scenarios: scenarios_doc.scenarios,
                software_versions: versions_doc.software_versions,
                last_version_report: versions_doc.last_version_report,
                triggered_scenarios: versions_doc.triggered_scenarios,
                pending_trigger_runs: runs_doc.pending_trigger_runs,
                ..Default::default()
            }
        } else {
            let content = std::fs::read_to_string(&crate::paths::get().legacy_database_file)
                .unwrap_or_default();
            serde_json::from_str(&content).unwrap_or_default()
        };
        if database.registered_agents.is_empty() {
            database.registered_agents = database.agents.clone();
        }
        log::info!(
            "Loaded database with scenarios={} and active_runs={}",
            database.scenarios.len(),
            database.runs.len()
        );
        database
    }

    pub fn save(&self) {
        let split_dir = crate::paths::get().database_dir.as_path();
        let _ = std::fs::create_dir_all(split_dir);

        let agents_doc = AgentsDocument {
            agents: self.agents.clone(),
        };
        let registered_agents_doc = RegisteredAgentsDocument {
            registered_agents: self.registered_agents.clone(),
        };
        let scenarios_doc = ScenariosDocument {
            scenarios: self.scenarios.clone(),
        };
        let runs_doc = RunsDocument {
            runs: self.runs.clone(),
            agent_runs: self.agent_runs.clone(),
            pending_trigger_runs: self.pending_trigger_runs.clone(),
        };
        let versions_doc = VersionsDocument {
            software_versions: self.software_versions.clone(),
            last_version_report: self.last_version_report.clone(),
            triggered_scenarios: self.triggered_scenarios.clone(),
        };

        // Write human-readable split files for debugging convenience.
        write_json_document(&split_dir.join(AGENTS_DOC), &agents_doc);
        write_json_document(
            &split_dir.join(REGISTERED_AGENTS_DOC),
            &registered_agents_doc,
        );
        write_json_document(&split_dir.join(SCENARIOS_DOC), &scenarios_doc);
        write_json_document(&split_dir.join(RUNS_DOC), &runs_doc);
        write_json_document(&split_dir.join(VERSIONS_DOC), &versions_doc);

        // Write atomic single-file snapshot LAST. On next startup this file takes
        // priority, guaranteeing a consistent view even if the process crashed
        // mid-way through the split writes above.
        write_json_document(&split_dir.join(SNAPSHOT_DOC), self);
    }

    /// Writes a copy of the database to `<data dir>/backups/<name>.json` and returns its
    /// path. `name` is reduced to file-name-safe characters.
    pub fn save_as(&self, name: &str) -> std::io::Result<std::path::PathBuf> {
        let dir = &crate::paths::get().backups_dir;
        std::fs::create_dir_all(dir)?;
        let safe = crate::services::evidence::safe_component(&name.replace('.', ""));
        let path = dir.join(format!("{safe}.json"));
        let database = serde_json::to_vec_pretty(&self)?;
        crate::paths::write_private(&path, &database)?;
        Ok(path)
    }

    pub fn set_task(&mut self, task: AgentTaskResult) {
        let run = match self.runs.get_mut(&task.run_id) {
            Some(r) => r,
            None => {
                log::error!(
                    "Cannot record result for task {}: run_id '{}' not found — result discarded",
                    task.id,
                    task.run_id
                );
                return;
            }
        };
        // Verify the submitting agent was actually assigned this task.
        if let Some(owner) = run.reserved_tasks.get(&task.id) {
            if owner != &task.agent {
                log::error!(
                    "Task {} was reserved for agent '{}' but '{}' submitted a result — discarding",
                    task.id,
                    owner,
                    task.agent
                );
                return;
            }
        }
        let entry = run.state.entry(task.agent.clone()).or_default();
        // Dedup: ignore if a result was already recorded (e.g., duplicate on reconnect).
        if entry.results.contains_key(&task.id) {
            log::warn!(
                "Ignoring duplicate CompleteTask for task {} (already recorded)",
                task.id
            );
            return;
        }
        entry.last_task = Some(task.id);
        run.reserved_tasks.remove(&task.id);
        // M1: remove from the dispatch queue so the active scene/phase advances.
        run.pending_queue
            .remove(&(task.scene_id, task.phase_index, task.id));
        entry.results.insert(task.id, task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::scenario::CalculatedScenario;
    use moxidize_core::{
        action::TestActionType, err::MoxidizeError, parameters::TestParameters,
        tasks::AgentTaskResult,
    };
    use std::collections::BTreeSet;

    const RUN: &str = "run-1";

    fn make_run() -> ActiveRun {
        ActiveRun {
            run_id: RUN.into(),
            scenario: CalculatedScenario::default(),
            ..Default::default()
        }
    }

    fn make_result(task_id: u32, agent: &str) -> AgentTaskResult {
        AgentTaskResult {
            id: task_id,
            run_id: RUN.into(),
            scene_id: 0,
            phase_index: 0,
            agent: agent.into(),
            start: 0,
            end: 0,
            limit: 1000,
            action: TestActionType::Wait,
            parameters: TestParameters::new(),
            result: Ok(()),
        }
    }

    // ── Database defaults ─────────────────────────────────────────────────────

    #[test]
    fn should_default_pending_restores_to_empty_map() {
        assert!(Database::default().pending_restores.is_empty());

        let json_without_pending_restores = serde_json::json!({
            "agents": {},
            "scenarios": {},
            "pending_deprovisions": {},
        })
        .to_string();
        let deserialized: Database = serde_json::from_str(&json_without_pending_restores)
            .expect("Database missing pending_restores key should still deserialize");

        assert!(deserialized.pending_restores.is_empty());
    }

    // ── RunState transition tests ─────────────────────────────────────────────

    #[test]
    fn running_to_completed_succeeds() {
        let mut run = make_run();
        assert!(run.transition_state(RunState::Completed).is_ok());
        assert_eq!(run.run_state, RunState::Completed);
    }

    #[test]
    fn running_to_failed_succeeds() {
        let mut run = make_run();
        assert!(run.transition_state(RunState::Failed).is_ok());
        assert_eq!(run.run_state, RunState::Failed);
    }

    #[test]
    fn running_to_aborted_succeeds() {
        let mut run = make_run();
        assert!(run.transition_state(RunState::Aborted).is_ok());
        assert_eq!(run.run_state, RunState::Aborted);
    }

    #[test]
    fn terminal_state_refuses_further_transition() {
        let mut run = make_run();
        run.transition_state(RunState::Completed).unwrap();
        assert!(run.transition_state(RunState::Failed).is_err());
        assert_eq!(run.run_state, RunState::Completed);
    }

    #[test]
    fn failed_to_aborted_is_disallowed() {
        let mut run = make_run();
        run.transition_state(RunState::Failed).unwrap();
        assert!(run.transition_state(RunState::Aborted).is_err());
    }

    #[test]
    fn running_to_running_is_disallowed() {
        let mut run = make_run();
        assert!(run.transition_state(RunState::Running).is_err());
        assert_eq!(run.run_state, RunState::Running);
    }

    // ── set_task guard tests ──────────────────────────────────────────────────

    fn db_with_run() -> Database {
        let mut db = Database::default();
        db.runs.insert(RUN.into(), make_run());
        db
    }

    #[test]
    fn set_task_accepts_first_result() {
        let mut db = db_with_run();
        db.set_task(make_result(1, "agent-a"));
        let run = db.runs.get(RUN).unwrap();
        assert!(run.state.get("agent-a").unwrap().results.contains_key(&1));
    }

    #[test]
    fn set_task_drops_duplicate() {
        let mut db = db_with_run();
        db.set_task(make_result(1, "agent-a"));
        db.set_task(make_result(1, "agent-a")); // duplicate
        let run = db.runs.get(RUN).unwrap();
        assert_eq!(run.state.get("agent-a").unwrap().results.len(), 1);
    }

    #[test]
    fn set_task_discards_spoofed_result() {
        let mut db = db_with_run();
        // Reserve task 1 for "agent-a"
        db.runs
            .get_mut(RUN)
            .unwrap()
            .reserved_tasks
            .insert(1, "agent-a".into());
        // "agent-b" tries to submit
        db.set_task(make_result(1, "agent-b"));
        let run = db.runs.get(RUN).unwrap();
        assert!(
            run.state.get("agent-b").is_none(),
            "spoofed result must be discarded"
        );
        // The reservation is still intact
        assert!(run.reserved_tasks.contains_key(&1));
    }

    #[test]
    fn set_task_discards_result_for_unknown_run() {
        let mut db = Database::default(); // no runs
        db.set_task(make_result(1, "agent-a")); // should not panic
        assert!(db.runs.is_empty());
    }

    #[test]
    fn set_task_removes_entry_from_pending_queue() {
        let mut db = db_with_run();
        db.runs
            .get_mut(RUN)
            .unwrap()
            .pending_queue
            .insert((0, 0, 1));
        db.set_task(make_result(1, "agent-a"));
        let run = db.runs.get(RUN).unwrap();
        assert!(!run.pending_queue.contains(&(0, 0, 1)));
    }
}
