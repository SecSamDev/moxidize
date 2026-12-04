use std::{
    borrow::Cow,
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
    /// VMs provisioned for this run, released when the run ends.
    #[serde(default)]
    pub spawned_vms: Vec<SpawnedVm>,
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
    /// The run started with `requires_fresh_machine` cleared on every scene.
    #[serde(default)]
    pub ignore_fresh: bool,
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
    /// The bundle is being written right now (not persisted: a restart starts over).
    #[serde(skip)]
    pub archiving: bool,
    /// Checks already made for each open expectation, by task id (not persisted).
    #[serde(skip)]
    pub check_caches: BTreeMap<u32, crate::services::expectations::CheckCache>,
    /// Mock rules activated by `HttpMock` phases, with their counters.
    #[serde(default)]
    pub mocks: crate::services::mock::RunMocks,
    /// Session digest (see `services::attribution`) to the agent it was first seen from.
    #[serde(default)]
    pub sessions: BTreeMap<String, String>,
    /// Values tasks saved during the run (`HttpCall` `capture`), by name.
    #[serde(default)]
    pub variables: BTreeMap<String, crate::services::run_variables::CapturedVar>,
    /// The same values by the agent that saved them. A task dispatched to an agent sees that
    /// agent's own values over the run-wide ones, so a scene broadcast to several machines
    /// does not mix up their ids.
    #[serde(default)]
    pub agent_variables: BTreeMap<
        String,
        BTreeMap<String, crate::services::run_variables::CapturedVar>,
    >,
}

impl ActiveRun {
    /// The agent slots of the run's laboratory (see `CalculatedScenario::lab_slots`).
    pub fn lab_slots(&self) -> Vec<moxidize_core::scenario::LaboratoryAgentSlot> {
        self.scenario.lab_slots()
    }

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
    /// Agents that took part in a run that has since ended and still have to be told
    /// (`CleanTask`) so they can drop what the run kept on the machine.
    #[serde(default)]
    pub pending_run_cleanup: BTreeSet<String>,
    /// VMs of the snapshot VM pool leased to a run's binding, keyed by VM id.
    #[serde(default)]
    pub vm_leases: BTreeMap<u32, crate::services::vm_pool::VmLease>,
    /// Background saver notified by `save()`; never persisted.
    #[serde(skip)]
    saver: Option<super::saver::SaveSignal>,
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

/// A VM a spawner reported provisioning for a run (the `vm_id` of its `SpawnVm` result).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SpawnedVm {
    pub spawner_id: String,
    pub vm_id: String,
    pub template_id: String,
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

/// The split files borrow the database when written, so a save serializes without
/// cloning it, and own their data when read back.
#[derive(Debug, Serialize, Deserialize, Default)]
struct AgentsDocument<'a> {
    #[serde(default)]
    agents: Cow<'a, BTreeMap<String, ConnectAgent>>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct RegisteredAgentsDocument<'a> {
    #[serde(default)]
    registered_agents: Cow<'a, BTreeMap<String, ConnectAgent>>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct ScenariosDocument<'a> {
    #[serde(default)]
    scenarios: Cow<'a, BTreeMap<String, TestScenario>>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct RunsDocument<'a> {
    #[serde(default)]
    runs: Cow<'a, BTreeMap<String, ActiveRun>>,
    #[serde(default)]
    agent_runs: Cow<'a, BTreeMap<String, BTreeSet<String>>>,
    #[serde(default)]
    pending_trigger_runs: Cow<'a, [QueuedTriggeredRun]>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct VersionsDocument<'a> {
    #[serde(default)]
    software_versions: Cow<'a, BTreeMap<String, BTreeMap<String, SoftwareVersion>>>,
    #[serde(default)]
    last_version_report: Cow<'a, BTreeMap<String, u64>>,
    #[serde(default)]
    triggered_scenarios: Cow<'a, [TriggeredScenarioExecution]>,
}

/// `None` when the file is missing or cannot be parsed. A file that cannot be parsed
/// is copied aside first, under a name of its own so an earlier copy is never replaced.
fn try_read_json_document<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let content = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&content) {
        Ok(v) => Some(v),
        Err(e) => {
            let mut backup_name = path.file_name().unwrap_or_default().to_os_string();
            backup_name.push(format!(".corrupt-{}", crate::utils::now_milliseconds()));
            let backup = path.with_file_name(backup_name);
            log::error!(
                "Failed to parse '{}': {}. Keeping a copy at '{}'.",
                path.display(),
                e,
                backup.display()
            );
            if let Err(copy_error) = std::fs::copy(path, &backup) {
                log::error!("Could not copy '{}': {}", path.display(), copy_error);
            }
            None
        }
    }
}

fn read_json_document<T: DeserializeOwned + Default>(path: &Path) -> T {
    try_read_json_document(path).unwrap_or_default()
}

/// Pretty-printed bytes of `value`. A failure is logged: a save has no caller to
/// report it to.
fn serialize_document<T: Serialize>(name: &str, value: &T) -> Option<Vec<u8>> {
    match serde_json::to_vec_pretty(value) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            log::error!("Could not serialize '{}': {}", name, e);
            None
        }
    }
}

/// The database serialized under its lock, written afterwards without it.
pub struct SaveSet {
    /// Human-readable split files, also the fallback when the snapshot is damaged.
    documents: Vec<(&'static str, Vec<u8>)>,
    snapshot: Option<Vec<u8>>,
}

impl SaveSet {
    /// Writes into `split_dir` with the owner-only writers in `paths` (the database
    /// holds run parameters and agent data). Failures are logged.
    pub fn write(&self, split_dir: &Path) {
        if let Err(e) = std::fs::create_dir_all(split_dir) {
            log::error!("Could not create '{}': {}", split_dir.display(), e);
        }
        // Each split file is replaced whole, without a sync: the snapshot below is the
        // one that must survive a power cut.
        for (name, bytes) in &self.documents {
            let path = split_dir.join(name);
            if let Err(e) = crate::paths::write_private_replace(&path, bytes) {
                log::error!("Could not write '{}': {}", path.display(), e);
            }
        }
        // Written LAST. On next startup this file takes priority, guaranteeing a
        // consistent view even if the process crashed mid-way through the writes above.
        if let Some(bytes) = &self.snapshot {
            let path = split_dir.join(SNAPSHOT_DOC);
            if let Err(e) = crate::paths::write_private_atomic(&path, bytes) {
                log::error!("Could not write '{}': {}", path.display(), e);
            }
        }
    }
}

impl Database {
    /// Queues a `CleanTask` for every agent that took part in `run_id`: the agents
    /// holding results plus the ones the scenes are bound to (never `"server"`).
    /// Call it wherever a run ends, before the run is dropped.
    pub fn queue_run_cleanup(&mut self, run_id: &str) {
        let Some(run) = self.runs.get(run_id) else {
            return;
        };
        let agents: Vec<String> = run
            .state
            .keys()
            .chain(run.scene_agents.values())
            .filter(|agent| agent.as_str() != "server")
            .cloned()
            .collect();
        self.pending_run_cleanup.extend(agents);
    }

    pub fn load() -> Database {
        let paths = crate::paths::get();
        Self::load_from(&paths.database_dir, &paths.legacy_database_file)
    }

    /// Loads from `split_dir`, or from `legacy_file` when it holds no database yet.
    fn load_from(split_dir: &Path, legacy_file: &Path) -> Database {
        // Prefer the atomic snapshot when it parses — it was written last after all
        // split files, so it always reflects a fully-consistent save. A snapshot that
        // does not parse is set aside and the split files below are used instead.
        if let Some(db) = try_read_json_document::<Database>(&split_dir.join(SNAPSHOT_DOC)) {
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
            let agents_doc: AgentsDocument<'static> =
                read_json_document(&split_dir.join(AGENTS_DOC));
            let registered_agents_doc: RegisteredAgentsDocument<'static> =
                read_json_document(&split_dir.join(REGISTERED_AGENTS_DOC));
            let scenarios_doc: ScenariosDocument<'static> =
                read_json_document(&split_dir.join(SCENARIOS_DOC));
            let runs_doc: RunsDocument<'static> = read_json_document(&split_dir.join(RUNS_DOC));
            let versions_doc: VersionsDocument<'static> =
                read_json_document(&split_dir.join(VERSIONS_DOC));
            Database {
                agents: agents_doc.agents.into_owned(),
                registered_agents: registered_agents_doc.registered_agents.into_owned(),
                agent_runs: runs_doc.agent_runs.into_owned(),
                runs: runs_doc.runs.into_owned(),
                scenarios: scenarios_doc.scenarios.into_owned(),
                software_versions: versions_doc.software_versions.into_owned(),
                last_version_report: versions_doc.last_version_report.into_owned(),
                triggered_scenarios: versions_doc.triggered_scenarios.into_owned(),
                pending_trigger_runs: runs_doc.pending_trigger_runs.into_owned(),
                ..Default::default()
            }
        } else {
            let content = std::fs::read_to_string(legacy_file).unwrap_or_default();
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

    /// Hooks up the background saver: from then on `save()` only asks it to write.
    pub fn attach_saver(&mut self, signal: super::saver::SaveSignal) {
        self.saver = Some(signal);
    }

    /// Asks for the database to be persisted. With a saver attached this is a cheap
    /// request, coalesced with the others made in the same window; without one (tools
    /// and tests) it writes before returning.
    pub fn save(&self) {
        match &self.saver {
            Some(saver) => saver.request(),
            None => self.save_to(&crate::paths::get().database_dir),
        }
    }

    fn save_to(&self, split_dir: &Path) {
        self.capture().write(split_dir);
    }

    /// Serializes every document from borrows of `self`: no clone of the database.
    pub fn capture(&self) -> SaveSet {
        let documents = [
            (
                AGENTS_DOC,
                serialize_document(
                    AGENTS_DOC,
                    &AgentsDocument {
                        agents: Cow::Borrowed(&self.agents),
                    },
                ),
            ),
            (
                REGISTERED_AGENTS_DOC,
                serialize_document(
                    REGISTERED_AGENTS_DOC,
                    &RegisteredAgentsDocument {
                        registered_agents: Cow::Borrowed(&self.registered_agents),
                    },
                ),
            ),
            (
                SCENARIOS_DOC,
                serialize_document(
                    SCENARIOS_DOC,
                    &ScenariosDocument {
                        scenarios: Cow::Borrowed(&self.scenarios),
                    },
                ),
            ),
            (
                RUNS_DOC,
                serialize_document(
                    RUNS_DOC,
                    &RunsDocument {
                        runs: Cow::Borrowed(&self.runs),
                        agent_runs: Cow::Borrowed(&self.agent_runs),
                        pending_trigger_runs: Cow::Borrowed(self.pending_trigger_runs.as_slice()),
                    },
                ),
            ),
            (
                VERSIONS_DOC,
                serialize_document(
                    VERSIONS_DOC,
                    &VersionsDocument {
                        software_versions: Cow::Borrowed(&self.software_versions),
                        last_version_report: Cow::Borrowed(&self.last_version_report),
                        triggered_scenarios: Cow::Borrowed(self.triggered_scenarios.as_slice()),
                    },
                ),
            ),
        ];
        SaveSet {
            documents: documents
                .into_iter()
                .filter_map(|(name, bytes)| Some((name, bytes?)))
                .collect(),
            snapshot: serialize_document(SNAPSHOT_DOC, self),
        }
    }

    /// Writes a copy of the database to `<data dir>/backups/<name>.json` and returns its
    /// path. `name` is reduced to file-name-safe characters.
    pub fn save_as(&self, name: &str) -> std::io::Result<std::path::PathBuf> {
        let dir = &crate::paths::get().backups_dir;
        std::fs::create_dir_all(dir)?;
        let safe = crate::services::evidence::safe_component(&name.replace('.', ""));
        let path = dir.join(format!("{safe}.json"));
        let database = serde_json::to_vec_pretty(&self)?;
        crate::paths::write_private_atomic(&path, &database)?;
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
            outputs: Default::default(),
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

    // ── persistence tests ─────────────────────────────────────────────────────

    fn temp_database_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-db-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn should_fall_back_to_split_files_when_snapshot_is_corrupt() {
        let dir = temp_database_dir("corrupt-snapshot");
        let legacy = dir.join("legacy.json");
        let mut db = Database::default();
        db.scenarios.insert(
            "kept".into(),
            moxidize_core::scenario::TestScenario::default(),
        );
        db.save_to(&dir);
        std::fs::write(dir.join(SNAPSHOT_DOC), b"{ not json").unwrap();

        let loaded = Database::load_from(&dir, &legacy);
        assert!(loaded.scenarios.contains_key("kept"));

        // The next save must not replace the good data with an empty database.
        loaded.save_to(&dir);
        assert!(Database::load_from(&dir, &legacy)
            .scenarios
            .contains_key("kept"));
        assert!(std::fs::read_dir(&dir).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("snapshot.json.corrupt")));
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
