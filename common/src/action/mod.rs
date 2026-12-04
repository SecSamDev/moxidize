use std::{fmt, time::Duration};

use serde::{
    de::{self, Visitor},
    Deserialize, Deserializer, Serialize,
};

use crate::{
    err::MoxidizeResult,
    parameters::{ScenarioParameters, TestParameters},
};

use self::names::TASK_TIMEOUT;

pub mod download;
pub mod http;
pub mod execute;
pub mod install;
pub mod metrics;
pub mod names;
pub mod network;
pub mod process;
pub mod service;
pub mod upload;
pub mod wait;
pub mod watchlog;

#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub enum TestActionType {
    /// Install the application
    Install,
    /// Uninstall the application
    Uninstall,
    /// Try to install the application, but cant be done
    InstallWithError,
    /// Restart the application service
    RestartService,
    /// Stops the application service
    StopService,
    StartService,
    /// Checks that the service is running
    ServiceIsRunning,
    RestartHost,
    /// Wait some time
    Wait,
    Execute,
    /// Cleans the temporal folder associated with this test, not the real TMP folder
    CleanTmpFolder,
    CleanAppFolder,
    SetAppEnvVars,
    SetEnvVar,
    DeleteEnvVar,
    ResetAppEnvVars,
    StartUserSession,
    CloseUserSession,
    /// Wait for the agent to make an HTTP request and apply a script to the request
    HttpRequest,
    /// Wait for the agent to make an HTTP request and apply a script to the response
    HttpResponse,
    /// Install a rule the proxy answers matching requests with, instead of the upstream
    HttpMock,
    /// Remove mock rules installed by `HttpMock` (some by name, or all)
    HttpMockClear,
    /// Downloads a file
    Download,
    /// Uploads all new lines of a text file
    WatchLog,
    /// Stops listening for changes in a text file    
    WatchLogStop,
    /// Uploads a file from the agent to the server
    UploadArtifact,
    /// Starts taking CPU and RAM usage of a process by name
    StartMetricsForProcess,
    /// Stops taking CPU and RAM usage of a process by name
    StopMetricsForProcess,
    /// Starts taking CPU and RAM usage of a service
    StartMetricsForService,
    /// Stops taking CPU and RAM usage of a service
    StopMetricsForService,
    /// Requests a vm-spawner agent to provision a VM for testing
    SpawnVm,
    /// Starts a network disruption (NIC disable or firewall block)
    DisruptNetworkStart,
    /// Stops a previously started network disruption and restores connectivity
    DisruptNetworkStop,
    /// Poll a command until it exits 0 or the timeout elapses
    WaitForCondition,
    /// Verify that a file exists, does not exist, or contains a value
    AssertFile,
    /// Execute an inline script body written directly in the scenario YAML
    RunScript,
    /// Set or delete a Windows registry value
    SetRegistryKey,
    /// Kill a running process by name, optionally with a specific signal
    DisruptProcessKill,
    /// Make one HTTP request from the agent, check the answer and save values from it
    HttpCall,
    #[default]
    Null,
    Custom(String),
}
impl Serialize for TestActionType {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.into())
    }
}

impl<'a> From<&'a TestActionType> for &'a str {
    fn from(value: &TestActionType) -> &str {
        match value {
            TestActionType::Install => "Install",
            TestActionType::Wait => "Wait",
            TestActionType::Uninstall => "Uninstall",
            TestActionType::InstallWithError => "InstallWithError",
            TestActionType::RestartService => "RestartService",
            TestActionType::StopService => "StopService",
            TestActionType::StartService => "StartService",
            TestActionType::ServiceIsRunning => "ServiceIsRunning",
            TestActionType::RestartHost => "RestartHost",
            TestActionType::Execute => "Execute",
            TestActionType::CleanTmpFolder => "CleanTmpFolder",
            TestActionType::CleanAppFolder => "CleanAppFolder",
            TestActionType::SetAppEnvVars => "SetAppEnvVars",
            TestActionType::SetEnvVar => "SetEnvVar",
            TestActionType::DeleteEnvVar => "DeleteEnvVar",
            TestActionType::ResetAppEnvVars => "ResetAppEnvVars",
            TestActionType::StartUserSession => "StartUserSession",
            TestActionType::CloseUserSession => "CloseUserSession",
            TestActionType::Download => "Download",
            TestActionType::Null => "Null",
            TestActionType::HttpRequest => "HttpRequest",
            TestActionType::HttpResponse => "HttpResponse",
            TestActionType::HttpMock => "HttpMock",
            TestActionType::HttpMockClear => "HttpMockClear",
            TestActionType::WatchLog => "WatchLog",
            TestActionType::WatchLogStop => "WatchLogStop",
            TestActionType::UploadArtifact => "UploadArtifact",
            TestActionType::StartMetricsForProcess => "StartMetricsForProcess",
            TestActionType::StopMetricsForProcess => "StopMetricsForProcess",
            TestActionType::StartMetricsForService => "StartMetricsForService",
            TestActionType::StopMetricsForService => "StopMetricsForService",
            TestActionType::SpawnVm => "SpawnVm",
            TestActionType::DisruptNetworkStart => "DisruptNetworkStart",
            TestActionType::DisruptNetworkStop => "DisruptNetworkStop",
            TestActionType::WaitForCondition => "WaitForCondition",
            TestActionType::AssertFile => "AssertFile",
            TestActionType::RunScript => "RunScript",
            TestActionType::SetRegistryKey => "SetRegistryKey",
            TestActionType::DisruptProcessKill => "DisruptProcessKill",
            TestActionType::HttpCall => "HttpCall",
            TestActionType::Custom(v) => v.as_str(),
        }
    }
}
struct TestActionTypeVisitor;

impl<'de> Visitor<'de> for TestActionTypeVisitor {
    type Value = TestActionType;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a valid parameter type")
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(v.into())
    }
    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(v.as_str().into())
    }
}

impl<'de> Deserialize<'de> for TestActionType {
    fn deserialize<D>(deserializer: D) -> Result<TestActionType, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(TestActionTypeVisitor)
    }
}

impl From<&str> for TestActionType {
    fn from(value: &str) -> Self {
        match value {
            "Install" => TestActionType::Install,
            "Uninstall" => TestActionType::Uninstall,
            "InstallWithError" => TestActionType::InstallWithError,
            "RestartService" => TestActionType::RestartService,
            "StopService" => TestActionType::StopService,
            "StartService" => TestActionType::StartService,
            "RestartHost" => TestActionType::RestartHost,
            "Execute" => TestActionType::Execute,
            "CleanTmpFolder" => TestActionType::CleanTmpFolder,
            "CleanAppFolder" => TestActionType::CleanAppFolder,
            "SetAppEnvVars" => TestActionType::SetAppEnvVars,
            "SetEnvVar" => TestActionType::SetEnvVar,
            "DeleteEnvVar" => TestActionType::DeleteEnvVar,
            "ResetAppEnvVars" => TestActionType::ResetAppEnvVars,
            "StartUserSession" => TestActionType::StartUserSession,
            "CloseUserSession" => TestActionType::CloseUserSession,
            "StartMetricsForProcess" => TestActionType::StartMetricsForProcess,
            "StopMetricsForProcess" => TestActionType::StopMetricsForProcess,
            "StartMetricsForService" => TestActionType::StartMetricsForService,
            "StopMetricsForService" => TestActionType::StopMetricsForService,
            "SpawnVm" => TestActionType::SpawnVm,
            "DisruptNetworkStart" => TestActionType::DisruptNetworkStart,
            "DisruptNetworkStop" => TestActionType::DisruptNetworkStop,
            "WaitForCondition" => TestActionType::WaitForCondition,
            "AssertFile" => TestActionType::AssertFile,
            "RunScript" => TestActionType::RunScript,
            "SetRegistryKey" => TestActionType::SetRegistryKey,
            "DisruptProcessKill" => TestActionType::DisruptProcessKill,
            "HttpCall" => TestActionType::HttpCall,
            "Download" => TestActionType::Download,
            "Null" => TestActionType::Null,
            "Wait" => TestActionType::Wait,
            "ServiceIsRunning" => TestActionType::ServiceIsRunning,
            "HttpRequest" => TestActionType::HttpRequest,
            "HttpResponse" => TestActionType::HttpResponse,
            "HttpMock" => TestActionType::HttpMock,
            "HttpMockClear" => TestActionType::HttpMockClear,
            "WatchLog" => TestActionType::WatchLog,
            "WatchLogStop" => TestActionType::WatchLogStop,
            "UploadArtifact" => TestActionType::UploadArtifact,
            _ => TestActionType::Custom(value.to_string()),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, Hash)]
pub struct CustomAction {
    pub name: String,
    pub action: TestActionType,
    pub parameters: ScenarioParameters,
}

pub fn get_timeout_field(parameters: &TestParameters) -> MoxidizeResult<Duration> {
    Ok(parameters
        .get(TASK_TIMEOUT)
        .ok_or(format!("Install parameter {:?} not found", TASK_TIMEOUT))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected String".to_string())?)
}

pub fn get_duration_field(parameters: &TestParameters, field: &str) -> MoxidizeResult<Duration> {
    Ok(parameters
        .get(field)
        .ok_or(format!("Parameter {:?} not found", field))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected duration string".to_string())?)
}

pub fn get_string_field(parameters: &TestParameters, field: &str) -> MoxidizeResult<String> {
    Ok(parameters
        .get(field)
        .ok_or(format!("Parameter {:?} not found", field))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected String".to_string())?)
}

pub fn get_u64_field(parameters: &TestParameters, field: &str) -> MoxidizeResult<u64> {
    Ok(parameters
        .get(field)
        .ok_or(format!("Parameter {:?} not found", field))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected u64".to_string())?)
}

pub fn get_f32_field(parameters: &TestParameters, field: &str) -> MoxidizeResult<f32> {
    Ok(parameters
        .get(field)
        .ok_or(format!("Parameter {:?} not found", field))?
        .try_into()
        .map_err(|_| "Invalid parameter type, expected f32".to_string())?)
}
