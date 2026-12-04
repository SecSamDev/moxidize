use std::time::Duration;

use moxidize_core::{
    action::{
        names::{ENV_VARS_MAP, ENV_VAR_NAME},
        wait::WaitParameters,
        TestActionType,
    },
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
};

use crate::{
    common::{now_milliseconds, AgentTaskInternal},
    state::AgentState,
};

pub mod assert_file;
pub mod build;
pub mod condition;
pub mod download;
pub mod execute;
pub mod http;
pub mod installation;
pub mod machine;
pub mod metrics;
pub mod network;
pub mod process;
pub mod registry;
pub mod script;
pub mod service;
pub mod session;
pub mod spawn;
pub mod upload;
pub mod watchlog;
pub mod workspace;

/// Returned by `execute_action` to let the caller distinguish an in-progress
/// async action from a synchronously completed one.
pub enum ActionResult {
    /// The action has produced a result (success or error).
    /// The caller is responsible for recording `task.result` / `task.end`.
    Completed(MoxidizeResult<()>),
    /// The action is still running on a background thread.
    /// The caller should save the task and call `execute_action` again on the
    /// next loop iteration.
    Pending,
}

/// Execute an action dispatched from the server.
///
/// Long-running actions (Wait, Install, Download, Execute, SpawnVm) are
/// offloaded to a background thread so the main WebSocket loop remains
/// responsive.  On re-entry the function polls the thread and returns
/// `Pending` again if it is still running, or `Completed` when it finishes.
pub fn execute_action(
    origin_action: TestActionType,
    state: &mut AgentState,
    task: &mut AgentTaskInternal,
) -> ActionResult {
    // Drain any state effects (managed files, installer names) sent from a
    // previously spawned action thread before doing anything else.
    state.drain_state_effects();

    // If a background thread is already running for this task, poll it.
    if state.has_pending_action() {
        return match state.poll_pending_action() {
            Some(result) => ActionResult::Completed(result),
            None => ActionResult::Pending,
        };
    }

    // Resolve custom action and build merged parameters.
    let global_parameters = state.db.get_global_parameters();
    let commands = state.db.get_commands();
    let mut parameters: TestParameters = global_parameters.into();
    let mut action = origin_action.clone();
    if let TestActionType::Custom(ref ca) = origin_action {
        let ca = ca.clone();
        for command in commands {
            if command.name == ca {
                action = command.action.to_owned();
                let cmd_params: TestParameters = (&command.parameters).into();
                for (name, value) in cmd_params.inner() {
                    parameters.insert(name, value.clone());
                }
                break;
            }
        }
        if action == TestActionType::Null {
            return ActionResult::Completed(Err(MoxidizeError::Other(format!(
                "Custom action {} not found",
                ca
            ))));
        }
    }
    parameters.replace_with_vars(state.db.get_variables());

    // --- Async (thread-spawning) actions ---

    match &action {
        TestActionType::Wait => {
            let params = match WaitParameters::try_from(&parameters) {
                Ok(p) => p,
                Err(e) => return ActionResult::Completed(Err(e)),
            };
            let duration_millis = params.duration.as_millis() as i64;
            let elapsed = (now_milliseconds() - task.start).max(0);
            let remaining = duration_millis - elapsed;
            if remaining <= 0 {
                return ActionResult::Completed(Ok(()));
            }
            // Sleep at most 100 ms so the main loop stays responsive.
            std::thread::sleep(Duration::from_millis(remaining.min(100) as u64));
            return ActionResult::Pending;
        }

        TestActionType::Execute => {
            let params = parameters.clone();
            state.spawn_action(move |token| execute::execute_command(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::Download => {
            let params = parameters.clone();
            state.spawn_action(move |token| download::execute_download(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::UploadArtifact => {
            let params = parameters.clone();
            state.spawn_action(move |_token| upload::upload_artifact(&params));
            return ActionResult::Pending;
        }

        TestActionType::Install => {
            let params = parameters.clone();
            let effects_tx = state.state_effects_tx.clone();
            state.spawn_action(move |token| {
                installation::execute_install(&params, &effects_tx, &token)
            });
            return ActionResult::Pending;
        }

        TestActionType::Uninstall => {
            let params = parameters.clone();
            let effects_tx = state.state_effects_tx.clone();
            state.spawn_action(move |token| {
                installation::execute_uninstall(&params, &effects_tx, &token)
            });
            return ActionResult::Pending;
        }

        TestActionType::InstallWithError => {
            let params = parameters.clone();
            let effects_tx = state.state_effects_tx.clone();
            state.spawn_action(move |token| {
                installation::execute_install_with_error(&params, &effects_tx, &token)
            });
            return ActionResult::Pending;
        }

        TestActionType::WaitForCondition => {
            let params = parameters.clone();
            state.spawn_action(move |token| condition::wait_for_condition(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::RunScript => {
            let params = parameters.clone();
            state.spawn_action(move |token| script::run_script(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::HttpCall => {
            let params = parameters.clone();
            // The action retries on its own terms; the loop's generic retry would re-run the
            // whole request, a POST included.
            state.set_no_retry();
            let safe_to_repeat = match moxidize_core::action::http::HttpCallSpec::try_from(&params)
            {
                Ok(spec) => spec.retry_safe,
                Err(e) => return ActionResult::Completed(Err(e)),
            };
            if task.attempts > 0 && !safe_to_repeat {
                return ActionResult::Completed(Err(MoxidizeError::Other(
                    "HttpCall: the agent restarted while a request that is not retry-safe was in \
                     flight; not sent again"
                        .into(),
                )));
            }
            // Persist the attempt before the request leaves, so a restart can tell.
            task.attempts += 1;
            state.db.update_current_task(task.clone());
            state.db.save();
            let vars = state.db.get_variables().clone();
            let effects = state.state_effects_tx.clone();
            state.spawn_action(move |token| http::http_call(&params, &vars, &effects, &token));
            return ActionResult::Pending;
        }

        TestActionType::SpawnVm => {
            let params = parameters.clone();
            let spawn_commands = {
                let role_config = state.db.get_role_config();
                role_config
                    .vm_spawn_templates
                    .iter()
                    .map(|t| (t.id.clone(), t.command.clone()))
                    .collect()
            };
            let effects = state.state_effects_tx.clone();
            state.spawn_action(move |token| {
                spawn::spawn_vm_with_commands(&params, spawn_commands, &token, &effects)
            });
            return ActionResult::Pending;
        }

        TestActionType::StartUserSession => {
            let params = parameters.clone();
            state.spawn_action(move |token| session::start_user_session(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::CloseUserSession => {
            let params = parameters.clone();
            state.spawn_action(move |token| session::close_user_session(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::DisruptProcessKill => {
            let params = parameters.clone();
            state.spawn_action(move |token| process::disrupt_process_kill(&params, &token));
            return ActionResult::Pending;
        }

        TestActionType::DisruptNetworkStart => {
            let params = parameters.clone();
            let effects_tx = state.state_effects_tx.clone();
            state.spawn_action(move |token| {
                network::disrupt_network_start(&params, &effects_tx, &token)
            });
            return ActionResult::Pending;
        }

        _ => {}
    }

    // --- Synchronous (fast) actions ---
    let res = match &action {
        TestActionType::RestartService => service::restart_service(&parameters),
        TestActionType::StopService => service::stop_service(&parameters),
        TestActionType::StartService => service::start_service(&parameters),
        TestActionType::ServiceIsRunning => service::service_is_running(&parameters),
        TestActionType::RestartHost => machine::restart_host(&parameters),
        TestActionType::CleanTmpFolder => workspace::clean_tmp_folder(),
        TestActionType::CleanAppFolder => workspace::clean_app_folder(&parameters),
        TestActionType::SetAppEnvVars => {
            let res = workspace::set_app_env_vars(&parameters);
            if res.is_ok() {
                if let Some(vars) = parameters.get(ENV_VARS_MAP) {
                    if let Ok(map) =
                        <&std::collections::BTreeMap<String, TestParameter>>::try_from(vars)
                    {
                        for name in map.keys() {
                            state.db.add_managed_env_var(name.clone());
                        }
                        state.db.save();
                    }
                }
            }
            res
        }
        TestActionType::SetEnvVar => {
            let res = workspace::set_env_var(&parameters);
            if res.is_ok() {
                if let Some(v) = parameters.get(ENV_VAR_NAME) {
                    if let Ok(name) = <&str>::try_from(v) {
                        state.db.add_managed_env_var(name.to_string());
                        state.db.save();
                    }
                }
            }
            res
        }
        TestActionType::DeleteEnvVar => workspace::delete_env_var(&parameters),
        TestActionType::ResetAppEnvVars => workspace::reset_app_env_vars(&parameters),
        TestActionType::Null => Ok(()),
        TestActionType::HttpRequest => Err(MoxidizeError::InvalidInput(
            "HttpRequest is not implemented on this agent".into(),
        )),
        TestActionType::HttpResponse => Err(MoxidizeError::InvalidInput(
            "HttpResponse is not implemented on this agent".into(),
        )),
        TestActionType::HttpMock | TestActionType::HttpMockClear => {
            Err(MoxidizeError::InvalidInput(
                "HTTP mocks are applied by the server, not an agent".into(),
            ))
        }
        TestActionType::WatchLog => watchlog::start_listening_to_file_changes(&parameters, state),
        TestActionType::WatchLogStop => {
            watchlog::stop_listening_to_file_changes(&parameters, state)
        }
        TestActionType::StartMetricsForProcess => {
            metrics::start_metric_for_process(&parameters, state)
        }
        TestActionType::StopMetricsForProcess => {
            metrics::stop_metric_for_process(&parameters, state)
        }
        TestActionType::StartMetricsForService => {
            metrics::start_metric_for_service(&parameters, state)
        }
        TestActionType::StopMetricsForService => {
            metrics::stop_metric_for_service(&parameters, state)
        }
        TestActionType::DisruptNetworkStop => {
            network::disrupt_network_stop(&parameters).map(|record| {
                state.db.clear_disruption(&record);
            })
        }
        TestActionType::AssertFile => assert_file::assert_file(&parameters),
        TestActionType::SetRegistryKey => registry::set_registry_key(&parameters),
        TestActionType::Custom(name) => Err(MoxidizeError::Other(format!(
            "Custom action {} not found",
            name
        ))),
        // Async variants handled above; these arms are unreachable but required for exhaustiveness.
        TestActionType::Wait
        | TestActionType::Execute
        | TestActionType::Download
        | TestActionType::UploadArtifact
        | TestActionType::Install
        | TestActionType::Uninstall
        | TestActionType::InstallWithError
        | TestActionType::SpawnVm
        | TestActionType::WaitForCondition
        | TestActionType::RunScript
        | TestActionType::StartUserSession
        | TestActionType::CloseUserSession
        | TestActionType::DisruptProcessKill
        | TestActionType::HttpCall
        | TestActionType::DisruptNetworkStart => unreachable!(),
    };

    ActionResult::Completed(res)
}
