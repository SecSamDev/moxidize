use std::{collections::{BTreeMap, VecDeque}, path::Path, sync::{Arc, Mutex}};

use moxidize_core::{api::agent::{AgentRole, ConnectAgent, Os, SoftwareVersion}, scenario::TestScenario, tasks::AgentTaskResult};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::domains::scenario::CalculatedScenario;

#[derive(Clone)]
pub struct MemoryRepository {
    pub db : Arc<Mutex<Database>>,
    pub scenarios : Arc<Vec<TestScenario>> 
}

impl MemoryRepository {
    pub fn new(db : &Arc<Mutex<Database>>, scenarios : &Arc<Vec<TestScenario>> ) -> Self {
        Self {
            db : db.clone(),
            scenarios : scenarios.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct ActiveRun {
    pub run_id: String,
    pub scenario: CalculatedScenario,
    #[serde(default)]
    pub state: BTreeMap<String, AgentSceneState>,
    #[serde(default)]
    pub scene_agents: BTreeMap<String, String>,
    #[serde(default)]
    pub reserved_tasks: BTreeMap<u32, String>,
    #[serde(default)]
    pub pending_spawns: BTreeMap<u32, PendingSpawnRequest>,
    #[serde(default)]
    pub agent_queues: BTreeMap<String, VecDeque<u32>>,
    /// Set when this run was triggered by a version event.
    #[serde(default)]
    pub active_trigger_run: Option<QueuedTriggeredRun>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Database {
    /// Currently connected agents keyed by SMBIOS UUID.
    pub agents : BTreeMap<String, ConnectAgent>,
    /// Persisted list of all registered agents keyed by SMBIOS UUID.
    #[serde(default)]
    pub registered_agents: BTreeMap<String, ConnectAgent>,
    /// Maps agent_id -> run_id for agent-to-run pinning.
    #[serde(default)]
    pub agent_run: BTreeMap<String, String>,
    /// Active concurrent runs keyed by run_id.
    #[serde(default)]
    pub runs: BTreeMap<String, ActiveRun>,
    pub scenarios : BTreeMap<String, TestScenario>,
    #[serde(default)]
    pub software_versions: BTreeMap<String, BTreeMap<String, SoftwareVersion>>,
    #[serde(default)]
    pub last_version_report: BTreeMap<String, u64>,
    #[serde(default)]
    pub triggered_scenarios: Vec<TriggeredScenarioExecution>,
    #[serde(default)]
    pub pending_trigger_runs: Vec<QueuedTriggeredRun>,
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
    pub last_task : Option<u32>,
    pub results : BTreeMap<u32, AgentTaskResult>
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

const DATABASE_DIR: &str = "./database";
const LEGACY_DATABASE_FILE: &str = "./database.db";
const AGENTS_DOC: &str = "agents.json";
const REGISTERED_AGENTS_DOC: &str = "registered_agents.json";
const SCENARIOS_DOC: &str = "scenarios.json";
const RUNS_DOC: &str = "runs.json";
const VERSIONS_DOC: &str = "versions_triggers.json";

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
    agent_run: BTreeMap<String, String>,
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
    serde_json::from_str(&content).unwrap_or_default()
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
    if std::fs::write(&tmp_path, &serialized).is_err() {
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
        let split_dir = Path::new(DATABASE_DIR);
        let has_split_docs = split_dir.join(AGENTS_DOC).exists()
            || split_dir.join(REGISTERED_AGENTS_DOC).exists()
            || split_dir.join(SCENARIOS_DOC).exists()
            || split_dir.join(RUNS_DOC).exists()
            || split_dir.join(VERSIONS_DOC).exists();

        let mut database = if has_split_docs {
            let agents_doc: AgentsDocument = read_json_document(&split_dir.join(AGENTS_DOC));
            let registered_agents_doc: RegisteredAgentsDocument =
                read_json_document(&split_dir.join(REGISTERED_AGENTS_DOC));
            let scenarios_doc: ScenariosDocument = read_json_document(&split_dir.join(SCENARIOS_DOC));
            let runs_doc: RunsDocument = read_json_document(&split_dir.join(RUNS_DOC));
            let versions_doc: VersionsDocument = read_json_document(&split_dir.join(VERSIONS_DOC));
            Database {
                agents: agents_doc.agents,
                registered_agents: registered_agents_doc.registered_agents,
                agent_run: runs_doc.agent_run,
                runs: runs_doc.runs,
                scenarios: scenarios_doc.scenarios,
                software_versions: versions_doc.software_versions,
                last_version_report: versions_doc.last_version_report,
                triggered_scenarios: versions_doc.triggered_scenarios,
                pending_trigger_runs: runs_doc.pending_trigger_runs,
            }
        } else {
            let content = std::fs::read_to_string(LEGACY_DATABASE_FILE).unwrap_or_default();
            serde_json::from_str(&content).unwrap_or_default()
        };
        if database.registered_agents.is_empty() {
            database.registered_agents = database.agents.clone();
        }
        log::info!("Loaded database with scenarios={} and active_runs={}", database.scenarios.len(), database.runs.len());
        database
    }

    pub fn save(&self) {
        let split_dir = Path::new(DATABASE_DIR);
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
            agent_run: self.agent_run.clone(),
            pending_trigger_runs: self.pending_trigger_runs.clone(),
        };
        let versions_doc = VersionsDocument {
            software_versions: self.software_versions.clone(),
            last_version_report: self.last_version_report.clone(),
            triggered_scenarios: self.triggered_scenarios.clone(),
        };

        write_json_document(&split_dir.join(AGENTS_DOC), &agents_doc);
        write_json_document(&split_dir.join(REGISTERED_AGENTS_DOC), &registered_agents_doc);
        write_json_document(&split_dir.join(SCENARIOS_DOC), &scenarios_doc);
        write_json_document(&split_dir.join(RUNS_DOC), &runs_doc);
        write_json_document(&split_dir.join(VERSIONS_DOC), &versions_doc);
    }

    pub fn save_as(&self, name : &str) {
        let database = serde_json::to_vec_pretty(&self).unwrap_or_default();
        let pth = format!("./{}.json",name.replace('.', ""));
        std::fs::write(pth, database.as_slice()).unwrap_or_default();
    }

    pub fn set_task(&mut self, task: AgentTaskResult) {
        let run = match self.runs.get_mut(&task.run_id) {
            Some(r) => r,
            None => {
                // Fallback: try any run (handles tasks without run_id set)
                match self.runs.values_mut().next() {
                    Some(r) => r,
                    None => return,
                }
            }
        };
        let entry = run.state.entry(task.agent.clone()).or_default();
        entry.last_task = Some(task.id);
        run.reserved_tasks.remove(&task.id);
        entry.results.insert(task.id, task);
    }
}