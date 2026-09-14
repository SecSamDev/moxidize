use serde::{Deserialize, Serialize};

use crate::{
    action::CustomAction,
    parameters::ScenarioParameters,
    tasks::{AgentTask, AgentTaskResult},
    variables::ScenarioVariables,
};

/// Bump this when AgentRequest or AgentResponse variants are added/removed.
/// Server and agent log a warning when versions differ rather than hard-failing,
/// allowing for rolling upgrades.
pub const PROTOCOL_VERSION: u8 = 1;

/// Connection status for an agent, as reported to the user CLI: the last-known
/// `ConnectAgent` info plus whether it's currently connected and when it was last seen.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentStatus {
    pub agent: ConnectAgent,
    pub connected: bool,
    /// Millisecond epoch timestamp of the last heartbeat/message from this agent.
    #[serde(default)]
    pub last_seen_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConnectAgent {
    pub id: String,
    pub hostname: String,
    pub os: Os,
    #[serde(default, deserialize_with = "crate::common::deserialize_null_default")]
    pub os_version: String,
    pub arch: Arch,
    pub ip: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub role: AgentRole,
    #[serde(default)]
    pub capabilities: AgentCapabilities,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum AgentRole {
    #[default]
    #[serde(alias = "Tester")]
    RunExecutor,
    VmSpawner,
    VersionDetector,
    ArtifactCollector,
    Builder,
}

impl AgentRole {
    pub fn is_executor(&self) -> bool {
        matches!(self, AgentRole::RunExecutor)
    }

    pub fn is_builder(&self) -> bool {
        matches!(self, AgentRole::Builder)
    }
}

impl From<&str> for AgentRole {
    fn from(value: &str) -> Self {
        match value {
            "RunExecutor" | "Tester" => AgentRole::RunExecutor,
            "VmSpawner" => AgentRole::VmSpawner,
            "VersionDetector" => AgentRole::VersionDetector,
            "ArtifactCollector" => AgentRole::ArtifactCollector,
            "Builder" => AgentRole::Builder,
            _ => AgentRole::RunExecutor,
        }
    }
}

impl From<AgentRole> for &'static str {
    fn from(value: AgentRole) -> Self {
        match value {
            AgentRole::RunExecutor => "RunExecutor",
            AgentRole::VmSpawner => "VmSpawner",
            AgentRole::VersionDetector => "VersionDetector",
            AgentRole::ArtifactCollector => "ArtifactCollector",
            AgentRole::Builder => "Builder",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SoftwareVersion {
    pub software: String,
    pub version: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SoftwareVersionReport {
    #[serde(default)]
    pub report_id: u64,
    #[serde(default)]
    pub observed_at: i64,
    #[serde(default)]
    pub versions: Vec<SoftwareVersion>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub vm_templates: Vec<VmTemplate>,
    #[serde(default)]
    pub build_commands: Vec<BuildCommand>,
    #[serde(default)]
    pub max_concurrent_vms: u32,
    #[serde(default)]
    pub available_capacity: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildCommand {
    pub name: String,
    pub command_template: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RoleRuntimeConfig {
    #[serde(default)]
    pub role: AgentRole,
    #[serde(default)]
    pub vm_spawn_templates: Vec<VmSpawnTemplateConfig>,
    #[serde(default)]
    pub build_commands: Vec<BuildCommand>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmSpawnTemplateConfig {
    pub id: String,
    pub os: Os,
    pub command: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Named snapshot this template resets to instead of deprovision+reprovision, if any.
    #[serde(default)]
    pub base_snapshot: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmTemplate {
    pub id: String,
    pub os: Os,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
    Mac,
}
impl Default for Os {
    fn default() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
        #[cfg(target_os = "macos")]
        {
            Self::Mac
        }
    }
}
impl From<&str> for Os {
    fn from(value: &str) -> Self {
        match value {
            "Windows" => Os::Windows,
            "Linux" => Os::Linux,
            "Mac" => Os::Mac,
            _ => Os::Windows,
        }
    }
}
impl From<Os> for &str {
    fn from(value: Os) -> Self {
        match value {
            Os::Windows => "Windows",
            Os::Linux => "Linux",
            Os::Mac => "Mac",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Arch {
    X64,
    X86,
    ARM64,
}
impl Default for Arch {
    fn default() -> Self {
        #[cfg(target_arch = "x86_64")]
        {
            Self::X64
        }
        #[cfg(target_arch = "x86")]
        {
            Self::X86
        }
        #[cfg(target_arch = "aarch64")]
        {
            Self::ARM64
        }
    }
}

impl From<&str> for Arch {
    fn from(value: &str) -> Self {
        match value {
            "X64" => Arch::X64,
            "X86" => Arch::X86,
            "ARM64" => Arch::ARM64,
            _ => Arch::X64,
        }
    }
}
impl From<Arch> for &str {
    fn from(value: Arch) -> Self {
        match value {
            Arch::X64 => "X64",
            Arch::X86 => "X86",
            Arch::ARM64 => "ARM64",
        }
    }
}

pub fn native_arch_str() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "x86_64"
    }
    #[cfg(target_arch = "x86")]
    {
        "x86"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "aarch64"
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DownloadFileRequest {
    pub filename: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct NotifyCompletedTaskReq<'a> {
    pub task: &'a AgentTask,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyCompletedTaskReqOwn {
    pub task: AgentTask,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotifyCompletedTaskRes {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NextTaskForAgentReq {
    pub hostname: String,
    pub agent_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NextTaskForAgentRes {
    pub task: Option<AgentTask>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppLog {
    pub msg: String,
    pub file: String,
    pub agent: String,
    /// Task ID that was active when this log was emitted. None for logs from legacy agents.
    #[serde(default)]
    pub task_id: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildTask {
    /// Name of the build config (from scenario)
    pub name: String,
    /// URL or path where the source archive can be fetched
    pub source_url: String,
    /// Shell command to execute (may contain `{source_dir}` and `{output_dir}` placeholders)
    pub build_command: String,
    /// Name under which the produced artifact should be registered on the server
    pub output_artifact_name: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildResult {
    pub name: String,
    pub success: bool,
    #[serde(default)]
    pub error: Option<String>,
    /// URL at which the produced artifact can be downloaded (populated by the agent after upload)
    #[serde(default)]
    pub artifact_url: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub enum VmStatus {
    #[default]
    Starting,
    Ready,
    Stopping,
    Failed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ActiveVm {
    pub vm_id: String,
    pub template_id: String,
    /// ID of the RunExecutor agent that is using this VM (if any)
    #[serde(default)]
    pub agent_id: Option<String>,
    pub status: VmStatus,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmStatusReport {
    pub active_vms: Vec<ActiveVm>,
    pub max_capacity: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmDeprovisionRequest {
    pub vm_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmRestoreRequest {
    pub vm_id: String,
    pub snapshot_name: String,
}

/// Request from agent to server
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum AgentRequest {
    /// Agent uploads a log
    Log(String),
    AppLog(AppLog),
    /// Agent asks for the next task. Requires the hash of the parameters + customactions
    NextTask(u64),
    /// Agent completes a task
    CompleteTask(AgentTaskResult),
    /// Version detector reports discovered software versions
    VersionReport(SoftwareVersionReport),
    /// Builder agent reports the result of a build
    BuildResult(BuildResult),
    /// VmSpawner agent reports current VM pool status
    VmStatus(VmStatusReport),
    #[default]
    HeartBeat,
}
/// Response from server to agent
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum AgentResponse {
    NextTask(AgentTask),
    CleanTask,
    CustomActions(Vec<CustomAction>),
    Parameters(ScenarioParameters),
    Variables(ScenarioVariables),
    RoleConfig(RoleRuntimeConfig),
    /// Server dispatches a build job to a builder agent
    BuildTask(BuildTask),
    /// Server asks a VmSpawner to deprovision a specific VM
    VmDeprovision(VmDeprovisionRequest),
    /// Server asks a VmSpawner to restore a specific VM to a named snapshot
    VmRestore(VmRestoreRequest),
    Stop,
    #[default]
    Wait,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_roundtrip_vm_restore_response_through_json() {
        let response = AgentResponse::VmRestore(VmRestoreRequest {
            vm_id: "vm-1".into(),
            snapshot_name: "base".into(),
        });

        let bytes = serde_json::to_vec(&response).expect("serialize AgentResponse::VmRestore");
        let deserialized: AgentResponse =
            serde_json::from_slice(&bytes).expect("deserialize AgentResponse::VmRestore");

        assert!(matches!(
            deserialized,
            AgentResponse::VmRestore(r) if r.vm_id == "vm-1" && r.snapshot_name == "base"
        ));
    }
}
