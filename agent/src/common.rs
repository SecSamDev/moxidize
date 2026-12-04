use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use moxidize_core::{
    action::TestActionType, err::MoxidizeError, parameters::TestParameters, tasks::AgentTaskResult,
};
use serde::{Deserialize, Serialize};

/// Side-effects reported from an action thread back to the main agent loop so
/// the main thread can apply them to AgentState without shared mutable access.
pub enum StateEffect {
    RecordManagedFile(PathBuf),
    RecordInstaller(crate::db::TrackedInstaller),
    /// Like `RecordInstaller`, and drops the tracked installs this one supersedes
    /// (same package, or file name in the list) without uninstalling them.
    RecordUpgrade(crate::db::TrackedInstaller, Vec<String>),
    /// The id of the VM a `SpawnVm` action provisioned, reported back to the server
    /// in the task result so it can release the VM when the run ends.
    RecordSpawnedVm(String),
    /// A network disruption was applied and is not undone yet.
    RecordDisruption(crate::db::ActiveDisruption),
    /// The disruption was undone.
    ClearDisruption(crate::db::ActiveDisruption),
    /// Values an action saved for later phases; they go back in the task result.
    RecordOutputs(std::collections::BTreeMap<String, moxidize_core::tasks::TaskOutput>),
}

/// Shared flag letting the main loop tell a background action thread to give
/// up early — e.g. when the task's own duration limit is reached — instead of
/// abandoning it to run (and hold its child process/socket open) until its own
/// internal bound elapses on its own.
#[derive(Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgentTaskInternal {
    pub id: u32,
    pub scene_id: u32,
    #[serde(default = "moxidize_core::tasks::default_phase_index")]
    pub phase_index: u32,
    pub agent: String,
    pub limit: i64,
    pub start: i64,
    pub end: Option<i64>,
    pub action: TestActionType,
    pub parameters: TestParameters,
    pub result: Option<Result<(), MoxidizeError>>,
    #[serde(default)]
    pub trace_id: String,
    #[serde(default)]
    pub run_id: String,
    /// The host reboot was requested. The task completes when the agent is back up,
    /// so it must not request the reboot again while the machine is going down.
    #[serde(default)]
    pub reboot_requested: bool,
    /// Values the action saved for later phases, sent with the result.
    #[serde(default)]
    pub outputs: std::collections::BTreeMap<String, moxidize_core::tasks::TaskOutput>,
    /// Times the action was started. An action that must not run twice (`HttpCall` that is not
    /// retry-safe) refuses to start again after an agent restart.
    #[serde(default)]
    pub attempts: u32,
}

pub enum StopCommand {
    Shutdown,
    Stop,
}

pub fn now_milliseconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[cfg(target_os = "windows")]
pub fn get_home() -> PathBuf {
    PathBuf::from(r"C:\ProgramData\Moxidize")
}

#[cfg(target_os = "linux")]
pub fn get_home() -> PathBuf {
    PathBuf::from("/var/lib/moxidize-agent")
}

#[cfg(target_os = "linux")]
fn create_home(home: &std::path::Path) {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o750)
        .create(home)
        .unwrap();
}

#[cfg(not(target_os = "linux"))]
fn create_home(home: &std::path::Path) {
    std::fs::create_dir_all(home).unwrap();
}

pub fn set_home() {
    let home = get_home();
    if !home.exists() {
        create_home(&home);
    }
    std::env::set_current_dir(home).expect("Must configure current dir for agent");
}
/// Creates a new file in the workspace
pub fn create_file_path_in_workspace(filename: &str) -> PathBuf {
    std::env::current_dir().unwrap().join(filename)
}
/// Creates a new file in the temp workspace
pub fn create_file_in_temp(filename: &str) -> PathBuf {
    std::env::current_dir().unwrap().join("temp").join(filename)
}
/// Creates a new file in the APP temp workspace
pub fn create_file_in_app_temp(filename: &str) -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .join("app_temp")
        .join(filename)
}
/// Creates a new file in the User temp workspace
pub fn create_file_in_user_temp(filename: &str) -> PathBuf {
    std::env::current_dir()
        .unwrap()
        .join("user_temp")
        .join(filename)
}

impl From<AgentTaskInternal> for AgentTaskResult {
    fn from(v: AgentTaskInternal) -> Self {
        AgentTaskResult {
            outputs: v.outputs,
            scene_id: v.scene_id,
            phase_index: v.phase_index,
            action: v.action,
            agent: v.agent,
            end: v.end.unwrap_or_default(),
            id: v.id,
            limit: v.limit,
            parameters: v.parameters,
            result: v.result.unwrap_or_else(|| Ok(())),
            start: v.start,
            run_id: v.run_id,
        }
    }
}

pub struct MetricCalculator {
    pub cpu_sum: f64,
    pub ram_sum: u64,
    pub samples: usize,
    pub cpu_samples: Vec<f32>,
    pub ram_samples: Vec<u64>,
}

impl MetricCalculator {
    pub fn new() -> Self {
        Self {
            cpu_sum: 0.0,
            ram_sum: 0,
            samples: 0,
            cpu_samples: Vec::new(),
            ram_samples: Vec::new(),
        }
    }

    pub fn add(&mut self, ram: u64, cpu: f32) {
        let (cpu_s, ram_s, samples) = match self.ram_sum.checked_add(ram) {
            Some(v) => (self.cpu_sum + cpu as f64, v, self.samples + 1),
            None => {
                let avg_cpu = self.cpu_sum / (self.samples as f64);
                let avg_ram = self.ram_sum / (self.samples as u64);
                (avg_cpu + cpu as f64, avg_ram + ram, 2)
            }
        };
        self.samples = samples;
        self.cpu_sum = cpu_s;
        self.ram_sum = ram_s;
        self.cpu_samples.push(cpu);
        self.ram_samples.push(ram);
    }

    pub fn calculate(&self) -> (u64, f32) {
        let avg_cpu = self.cpu_sum / (self.samples as f64);
        let avg_ram = self.ram_sum / (self.samples as u64);
        (avg_ram, avg_cpu as f32)
    }

    /// Returns the p-th percentile (0.0–1.0) of CPU samples, or 0.0 if no samples.
    pub fn percentile_cpu(&self, p: f64) -> f32 {
        if self.cpu_samples.is_empty() {
            return 0.0;
        }
        let mut sorted = self.cpu_samples.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((p * (sorted.len() as f64 - 1.0)).round() as usize).min(sorted.len() - 1);
        sorted[idx]
    }

    /// Returns the p-th percentile (0.0–1.0) of RAM samples, or 0 if no samples.
    pub fn percentile_ram(&self, p: f64) -> u64 {
        if self.ram_samples.is_empty() {
            return 0;
        }
        let mut sorted = self.ram_samples.clone();
        sorted.sort_unstable();
        let idx = ((p * (sorted.len() as f64 - 1.0)).round() as usize).min(sorted.len() - 1);
        sorted[idx]
    }

    /// Count how many CPU samples exceed `threshold`.
    pub fn cpu_spike_count(&self, threshold: f32) -> usize {
        self.cpu_samples.iter().filter(|&&v| v > threshold).count()
    }
}

impl From<&AgentTaskInternal> for AgentTaskResult {
    fn from(v: &AgentTaskInternal) -> Self {
        AgentTaskResult {
            outputs: v.outputs.clone(),
            scene_id: v.scene_id,
            phase_index: v.phase_index,
            action: v.action.clone(),
            agent: v.agent.clone(),
            end: v.end.unwrap_or_default(),
            id: v.id,
            limit: v.limit,
            parameters: v.parameters.clone(),
            result: v.result.clone().unwrap_or_else(|| Ok(())),
            start: v.start,
            run_id: v.run_id.clone(),
        }
    }
}
