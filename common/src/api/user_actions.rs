use serde::{Serialize, Deserialize};

use crate::err::MoxidizeResult;

use super::{agent::AppLog, Log, TestingReport};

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
    StopScenario,
    StopRun(String),
    ListRuns,
    CreateScenario(CreateScenario),
    EnumerateScenarios,
    EnumerateTestingScenarios,
    EnumerateAgents,
    RemoveAgent(String),
    Report,
    #[default]
    None
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CreateScenario {
    pub base_id : String,
    pub id : String
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StartScenario {
    pub id : String,
    #[serde(default)]
    pub lab : Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LogSubscription {
    pub agent : String
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub enum UserActionResponse {
    AgentCompletion((u32,u32)),
    Logs(Log),
    AppLogs(AppLog),
    BackupDB(MoxidizeResult<()>),
    StartScenario(MoxidizeResult<String>),
    StartScenarioAllLabs(MoxidizeResult<Vec<String>>),
    StopScenario(MoxidizeResult<()>),
    StopRun(MoxidizeResult<()>),
    ListRuns(Vec<String>),
    CreateScenario(MoxidizeResult<()>),
    EnumerateScenarios(Vec<String>),
    EnumerateTestingScenarios(Vec<String>),
    EnumerateAgents(Vec<String>),
    RemoveAgent(MoxidizeResult<()>),
    Report(TestingReport),
    #[default]
    None
}
#[test]
#[ignore]
fn should_serialize_and_deserialize() {
    let action = UserAction::StartScenario("scenario 1".into());
    let txt = serde_json::to_string(&action).unwrap();
    println!("{}",txt);
    // {"TestScenario":"scenario 1"}
}