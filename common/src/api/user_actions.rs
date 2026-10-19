use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::err::MoxidizeResult;
use crate::scenario::{ScenarioSummary, TestingScenarioSummary};

use super::{
    agent::{AgentStatus, AppLog},
    run::RunSummary,
    Log, TestingReport,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum UserAction {
    BackupDB(String),
    AgentLogsAll,
    StopAgentLogs,
    AgentLogs(LogSubscription),
    AppLogsAll,
    AppLogs(LogSubscription),
    StopAppLogs,
    NoLogs,
    StartScenario(StartScenario),
    StartScenarioAllLabs(String),
    QuickRun(QuickRunConfig),
    StopScenario,
    StopRun(String),
    ListRuns,
    CreateScenario(CreateScenario),
    EnumerateScenarios,
    /// The profiles the server offers (`--profile NAME`).
    EnumerateProfiles,
    EnumerateTestingScenarios,
    EnumerateAgents,
    RemoveAgent(String),
    Report(Option<String>),
    /// Hot-reload scenario YAML files from the scenarios/ directory
    ReloadScenarios,
    /// Re-clone a testing scenario's content from its base file scenario
    ResyncTestingScenario(String),
    #[default]
    None,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateScenario {
    pub base_id: String,
    pub id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartScenario {
    pub id: String,
    #[serde(default)]
    pub lab: Option<String>,
    /// Profiles applied after the scenario's `default_profiles`; later ones win.
    #[serde(default)]
    pub profiles: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QuickRunConfig {
    #[serde(default)]
    pub scenario_id: Option<String>,
    #[serde(default)]
    pub inline_scenario: Option<String>,
    #[serde(default)]
    pub lab: Option<String>,
    #[serde(default)]
    pub parameter_overrides: BTreeMap<String, String>,
    #[serde(default)]
    pub variable_overrides: BTreeMap<String, String>,
    /// Profiles applied after the scenario's `default_profiles`; later ones win. Explicit
    /// parameter and variable overrides win over all of them.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Override the remote proxy target for this run only. Takes precedence over
    /// the scenario-level `remote_server` and the `REMOTE_SERVER` environment variable.
    #[serde(default)]
    pub remote_server_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogSubscription {
    pub agent: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum UserActionResponse {
    AgentCompletion((u32, u32)),
    Logs(Log),
    AppLogs(AppLog),
    BackupDB(MoxidizeResult<()>),
    StartScenario(MoxidizeResult<String>),
    StartScenarioAllLabs(MoxidizeResult<Vec<String>>),
    QuickRunStarted(MoxidizeResult<String>),
    StopScenario(MoxidizeResult<()>),
    StopRun(MoxidizeResult<()>),
    ListRuns(Vec<RunSummary>),
    CreateScenario(MoxidizeResult<()>),
    EnumerateScenarios(Vec<ScenarioSummary>),
    EnumerateProfiles(Vec<crate::api::ProfileSummary>),
    EnumerateTestingScenarios(Vec<TestingScenarioSummary>),
    EnumerateAgents(Vec<AgentStatus>),
    RemoveAgent(MoxidizeResult<()>),
    Report(TestingReport),
    ResyncTestingScenario(MoxidizeResult<()>),
    ReloadScenarios(crate::api::ReloadOutcome),
    #[default]
    None,
}
#[test]
#[ignore]
fn should_serialize_and_deserialize() {
    let action = UserAction::StartScenario(StartScenario {
        id: "scenario 1".into(),
        lab: None,
        profiles: Vec::new(),
    });
    let txt = serde_json::to_string(&action).unwrap();
    println!("{}", txt);
}
