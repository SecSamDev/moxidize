use std::time::Duration;

use moxidize_core::{action::{wait::WaitParameters, TestActionType}, err::{MoxidizeError, MoxidizeResult}, parameters::TestParameters};

use crate::{common::{now_milliseconds, AgentTaskInternal}, state::AgentState};

pub mod installation;
pub mod service;
pub mod machine;
pub mod network;
pub mod workspace;
pub mod watchlog;
pub mod upload;
pub mod metrics;
pub mod spawn;

/// Ejecutar una acción que viene desde el servidor, la idea es que esto produzca un TaskResult que se pueda enviar de vuelta al servidor
/// Además es necesario guardar el estado de la operación en una bbdd local, así como también la sobreescritura de acciones.
pub fn execute_action(origin_action : TestActionType, state : &mut AgentState, task : &mut AgentTaskInternal) -> MoxidizeResult<()> {
    let global_parameters = state.db.get_global_parameters();
    let commands = state.db.get_commands();
    let mut parameters: TestParameters = global_parameters.into();
    let mut action = origin_action.clone();
    if let TestActionType::Custom(ca) = origin_action {
        for command in commands {
            if command.name == ca {
                action = command.action.to_owned();
                // Override parameters with the ones from custom action
                let cmd_params : TestParameters = (&command.parameters).into();
                for (name, value) in cmd_params.inner() {
                    parameters.insert(name, value.clone());
                }
                break
            }
        };
        if action == TestActionType::Null {
            return Err(MoxidizeError::Other(format!("Custom action {} not found", ca)))
        }
    }
    parameters.replace_with_vars(state.db.get_variables());
    let res = match &action {
            TestActionType::Install => installation::execute_install(&parameters, state),
            TestActionType::Uninstall => installation::execute_uninstall(&parameters, state),
            TestActionType::InstallWithError => installation::execute_install_with_error(&parameters, state),
        TestActionType::RestartService => service::restart_service(&parameters),
        TestActionType::StopService => service::stop_service(&parameters),
        TestActionType::StartService => service::start_service(&parameters),
        TestActionType::ServiceIsRunning => service::service_is_running(&parameters),
        TestActionType::RestartHost => machine::restart_host(&parameters),
        TestActionType::Execute => Ok(()),
        TestActionType::UploadArtifact => upload::upload_artifact(&parameters),
        TestActionType::CleanTmpFolder => Ok(()),
        TestActionType::CleanAppFolder => Ok(()),
        TestActionType::SetAppEnvVars => Ok(()),
        TestActionType::SetEnvVar => Ok(()),
        TestActionType::DeleteEnvVar => Ok(()),
        TestActionType::ResetAppEnvVars => Ok(()),
        TestActionType::StartUserSession => Ok(()),
        TestActionType::CloseUserSession => Ok(()),
        TestActionType::Download => Ok(()),
        TestActionType::Null => Ok(()),
        TestActionType::HttpRequest => Ok(()),
        TestActionType::HttpResponse => Ok(()),
        TestActionType::Wait => {
            let parameters: WaitParameters = parameters.try_into()?;
            let elapsed = (now_milliseconds() - task.start).max(0).abs() as i64;
            let duration_millis = parameters.duration.as_millis() as i64;
            let remaining = duration_millis - elapsed;
            if remaining > 0 {
                std::thread::sleep(Duration::from_millis(remaining.min(100) as u64));
                return Ok(())
            }
            Ok(())
        },
        TestActionType::WatchLog => watchlog::start_listening_to_file_changes(&parameters, state),
        TestActionType::WatchLogStop => watchlog::stop_listening_to_file_changes(&parameters),
        TestActionType::Custom(action) => Err(moxidize_core::err::MoxidizeError::Other(format!("Custom action {} not found", action))),
        TestActionType::StartMetricsForProcess => Ok(()),
        TestActionType::StopMetricsForProcess => Ok(()),
        TestActionType::StartMetricsForService => metrics::start_metric_for_service(&parameters),
        TestActionType::StopMetricsForService => Ok(()),
        TestActionType::SpawnVm => spawn::spawn_vm(&parameters, state),
        TestActionType::DisruptNetworkStart => network::disrupt_network_start(&parameters),
        TestActionType::DisruptNetworkStop => network::disrupt_network_stop(&parameters),
    };
    task.result = Some(res);
    task.end = Some(now_milliseconds());
    if TestActionType::RestartHost == action {
        task.end = None;
        task.result = None;
    }
    Ok(())
}