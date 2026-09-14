use std::{
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    str::FromStr,
    sync::{
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
        Arc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::actions::build as build_actions;
use moxidize_core::{
    action::TestActionType,
    api::agent::{AgentCapabilities, AgentRequest, AgentResponse, ConnectAgent, VmTemplate},
    err::MoxidizeError,
    tasks::AgentTaskResult,
};
use rustls::{ClientConfig, RootCertStore};
use tungstenite::{handshake::client::generate_key, stream::MaybeTlsStream, Message, WebSocket};

use crate::{
    actions::{execute_action, installation::cleanup_tracked_installer, ActionResult},
    api::ca_cert_pem,
    common::{now_milliseconds, AgentTaskInternal, StopCommand},
    logging::init_logging,
    state::{AgentState, SERVER_ADDRESS, SERVER_PORT},
    sys_info::{get_hostname, get_os_version, get_system_uuid},
};

type WsClient = WebSocket<MaybeTlsStream<TcpStream>>;

/// How long the agent will tolerate hearing nothing at all from the server
/// (not even a WS ping, which the server sends every 30s) before concluding
/// the connection was silently dropped and forcing a reconnect.
const CONNECTION_STALE_TIMEOUT: Duration = Duration::from_secs(90);

pub fn wait_for_service_signal(
    signal_sender: SyncSender<StopCommand>,
    signal: Receiver<StopCommand>,
) {
    let receiver = init_logging();
    let mut state = AgentState::new(signal_sender);
    if let Some(v) = receiver {
        state.set_log_receiver(v);
    }
    let mut notified_start = false;
    //on_start_service(&mut state);
    'out: loop {
        if check_shutdown_signal(&signal, &mut state) {
            break 'out;
        }
        let mut client = match create_ws_client(&state) {
            Ok(v) => v,
            Err(e) => {
                log::warn!("Cannot connect to WS client: {}; retrying in 5s", e);
                std::thread::sleep(Duration::from_secs_f32(5.0));
                continue;
            }
        };
        // Reset any background threads left over from a previous connection session.
        state.reset_background_threads();
        state.reset_connection_watchdog();
        if !notified_start {
            // Notify of started agent
            notified_start = match on_start_service(&mut state, &mut client) {
                Some(v) => v,
                None => true,
            };
        }
        loop {
            if check_shutdown_signal(&signal, &mut state) {
                break 'out;
            }
            if let Err(e) = agent_loop(&mut state, &mut client) {
                log::warn!("{}", e);
                continue 'out;
            }
        }
    }
    state.db.save();
    log::info!("Stopping MoxidizeAgent");
}

fn agent_loop(state: &mut AgentState, client: &mut WsClient) -> Result<(), tungstenite::Error> {
    if state.connection_is_stale(CONNECTION_STALE_TIMEOUT) {
        return Err(tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "No data received from server within {:?}; forcing reconnect",
                CONNECTION_STALE_TIMEOUT
            ),
        )));
    }
    send_logs(state, client)?;
    read_messages(state, client)?;
    do_work(state, client)?;
    // Drain any state effects (e.g. managed files, installer names) produced by
    // background action threads during this loop iteration.
    state.drain_state_effects();
    // Flush deferred writes (config updates, phase tracking) accumulated this iteration.
    state.db.flush_if_dirty();
    Ok(())
}

fn check_shutdown_signal(signal: &Receiver<StopCommand>, state: &mut AgentState) -> bool {
    match signal.recv_timeout(Duration::from_secs_f32(0.2)) {
        Ok(_) => {
            // Both Stop and Shutdown mean the agent is going away — release
            // WatchLog/metrics threads either way, not just on Shutdown.
            state.reset_background_threads();
            return true;
        }
        Err(e) => {
            if let RecvTimeoutError::Disconnected = e {
                return true;
            }
        }
    };
    false
}

fn serialize_vm_templates(vm_templates: &[VmTemplate]) -> String {
    vm_templates
        .iter()
        .map(|template| {
            let os: &str = template.os.clone().into();
            format!("{}:{}", template.id, os)
        })
        .collect::<Vec<_>>()
        .join(";")
}

fn build_agent_registration(state: &AgentState) -> ConnectAgent {
    let registration = state.db.get_registration();
    let role_config = state.db.get_role_config();
    let role = registration
        .role
        .clone()
        .unwrap_or_else(|| role_config.role.clone());
    let build_commands = if role_config.build_commands.is_empty() {
        build_actions::build_commands_from_env()
    } else {
        role_config.build_commands.clone()
    };
    let (max_concurrent_vms, available_capacity) =
        if role == moxidize_core::api::agent::AgentRole::VmSpawner {
            match crate::hypervisor::detect_hypervisor() {
                Ok(hv) => (hv.max_capacity(), hv.available_capacity()),
                Err(_) => (0, 0),
            }
        } else {
            (0, 0)
        };

    let capabilities = AgentCapabilities {
        vm_templates: role_config
            .vm_spawn_templates
            .iter()
            .map(|template| VmTemplate {
                id: template.id.clone(),
                os: template.os.clone(),
                tags: template.tags.clone(),
            })
            .collect(),
        build_commands,
        max_concurrent_vms,
        available_capacity,
    };

    ConnectAgent {
        id: get_system_uuid().unwrap(),
        hostname: get_hostname().unwrap_or_default(),
        os_version: get_os_version().unwrap_or_default(),
        tags: registration.tags.clone(),
        role,
        capabilities,
        ..Default::default()
    }
}

/// Resolve and connect to `host:port` with a hard upper bound on how long the
/// calling thread can block.
///
/// The actual TCP handshake uses `TcpStream::connect_timeout`, which the OS
/// bounds natively — no helper thread involved, so a silently-dropped route
/// (the common case: a NAT/firewall that never sends a RST) can no longer
/// leave anything running behind it. DNS resolution has no timeout of its own
/// in `std`, so — only for that step — a helper thread is still used with
/// `recv_timeout` as the bound; if it fires, that thread is left to finish
/// resolving (or hang) on its own. This used to be true of the whole
/// connect, on every single reconnect attempt, with zero logging — the single
/// biggest source of unexplained thread growth on a flaky connection.
fn connect_with_timeout(host: &str, port: &str, timeout: Duration) -> std::io::Result<TcpStream> {
    let addr = format!("{}:{}", host, port);
    log::debug!("Connecting to {} (timeout {:?})", addr, timeout);
    let socket_addr = resolve_with_timeout(&addr, timeout)?;
    TcpStream::connect_timeout(&socket_addr, timeout)
}

fn resolve_with_timeout(addr: &str, timeout: Duration) -> std::io::Result<SocketAddr> {
    let addr_for_thread = addr.to_string();
    let (tx, rx) = sync_channel::<std::io::Result<Vec<SocketAddr>>>(1);
    std::thread::spawn(move || {
        let resolved = addr_for_thread
            .to_socket_addrs()
            .map(|it| it.collect::<Vec<_>>());
        let _ = tx.send(resolved);
    });
    let resolved = rx.recv_timeout(timeout).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "DNS resolution for '{}' timed out after {:?}",
                addr, timeout
            ),
        )
    })?;
    let addrs = resolved?;
    addrs.into_iter().next().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("No addresses resolved for '{}'", addr),
        )
    })
}

fn create_ws_client(state: &AgentState) -> Result<WsClient, tungstenite::Error> {
    // Load authentication token, self-enrolling via a compiled-in bootstrap
    // token (see `crate::auth::load_enrollment_token`) if no per-agent token
    // has been saved yet.
    let token = match crate::auth::load_agent_token() {
        Ok(t) => t,
        Err(e) => match crate::auth::load_enrollment_token() {
            Some(enroll_token) => enroll_agent(state, enroll_token).map_err(|e| {
                log::warn!("Agent enrollment failed: {}", e);
                tungstenite::Error::AlreadyClosed
            })?,
            None => {
                log::warn!("{}", e);
                return Err(tungstenite::Error::AlreadyClosed);
            }
        },
    };

    let registration = build_agent_registration(state);
    let route = format!("wss://{}:{}/_agent/connect", SERVER_ADDRESS, SERVER_PORT);
    let vm_templates = serialize_vm_templates(&registration.capabilities.vm_templates);
    let agent_tags = registration.tags.join(",");
    let uri = tungstenite::http::Uri::from_str(&route)?;
    let mut req_builder = tungstenite::http::Request::builder()
        .uri(&route)
        .version(tungstenite::http::Version::HTTP_11)
        .header("Sec-WebSocket-Protocol", "ws")
        .header("Sec-WebSocket-Key", generate_key())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Authorization", format!("Bearer {}", token))
        .header(
            "Moxidize-Protocol-Version",
            moxidize_core::api::agent::PROTOCOL_VERSION.to_string(),
        )
        .header("Agent-Id", registration.id.clone())
        .header("Agent-Host", registration.hostname.clone())
        .header("Agent-Arch", Into::<&str>::into(registration.arch.clone()))
        .header("Agent-Os", Into::<&str>::into(registration.os.clone()))
        .header("Agent-Role", Into::<&str>::into(registration.role.clone()))
        .header("Sec-WebSocket-Version", 13)
        .header("Host", uri.host().unwrap());
    if !registration.os_version.trim().is_empty() {
        req_builder = req_builder.header("Agent-Os-Version", registration.os_version.clone());
    }
    if !agent_tags.trim().is_empty() {
        req_builder = req_builder.header("Agent-Tags", agent_tags);
    }
    if !vm_templates.trim().is_empty() {
        req_builder = req_builder.header("Agent-Vm-Templates", vm_templates);
    }
    let request = tungstenite::handshake::client::Request::from(req_builder.body(())?);
    let mut root_store = RootCertStore::empty();
    let io_err = |msg: String| {
        tungstenite::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
    };
    let (cert_item, _) = rustls_pemfile::read_one_from_slice(ca_cert_pem())
        .map_err(|e| io_err(format!("Failed to parse CA certificate PEM: {e:?}")))?
        .ok_or_else(|| {
            io_err(
                "CA certificate PEM is empty — check MOXIDIZE_CA_CERT or ~/.moxidize/ca.crt"
                    .to_string(),
            )
        })?;
    let cert = match cert_item {
        rustls_pemfile::Item::X509Certificate(v) => v,
        _ => {
            return Err(io_err(
                "CA certificate is not an X.509 certificate".to_string(),
            ))
        }
    };
    root_store
        .add(cert)
        .map_err(|e| io_err(format!("Cannot add CA certificate to root store: {e}")))?;
    let config = Arc::new(
        ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth(),
    );
    let sock = connect_with_timeout(SERVER_ADDRESS, SERVER_PORT, Duration::from_secs(10))
        .map_err(tungstenite::Error::Io)?;

    let (client, _response) = tungstenite::client_tls_with_config(
        request,
        sock,
        None,
        Some(tungstenite::Connector::Rustls(config)),
    )
    .map_err(|e| match e {
        tungstenite::HandshakeError::Failure(e) => e,
        tungstenite::HandshakeError::Interrupted(_) => tungstenite::Error::Io(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "TLS handshake interrupted",
        )),
    })?;
    if let MaybeTlsStream::Rustls(stream) = client.get_ref() {
        //let _ = stream.set_nonblocking(true);
        let _ = stream
            .sock
            .set_read_timeout(Some(Duration::from_secs_f32(0.2)));
        let _ = stream
            .sock
            .set_write_timeout(Some(Duration::from_secs_f32(5.0)));
    }
    log::info!("Agent connected to: {}", route);
    Ok(client)
}

/// Self-enroll using the shared bootstrap token compiled into this binary,
/// exchanging it for a unique per-agent token which is then saved to disk
/// via `crate::auth::save_agent_token` for all future connections.
fn enroll_agent(state: &AgentState, enroll_token: &str) -> Result<String, MoxidizeError> {
    #[derive(serde::Deserialize)]
    struct EnrollResponse {
        agent_token: String,
    }

    let registration = build_agent_registration(state);
    let url = format!("https://{}:{}/_agent/enroll", SERVER_ADDRESS, SERVER_PORT);
    let response = crate::api::http_client()
        .post(&url)
        .header("Authorization", format!("Bearer {}", enroll_token))
        .header("Agent-Id", registration.id.clone())
        .header("Agent-Host", registration.hostname.clone())
        .header("Agent-Arch", Into::<&str>::into(registration.arch.clone()))
        .header("Agent-Os", Into::<&str>::into(registration.os.clone()))
        .header("Agent-Role", Into::<&str>::into(registration.role.clone()))
        .send()
        .map_err(|e| MoxidizeError::Io(format!("Enrollment request failed: {}", e)))?;

    let response = response
        .error_for_status()
        .map_err(|e| MoxidizeError::Other(format!("Enrollment rejected by server: {}", e)))?;

    let parsed: EnrollResponse = response
        .json()
        .map_err(|e| MoxidizeError::Other(format!("Cannot parse enrollment response: {}", e)))?;

    crate::auth::save_agent_token(&parsed.agent_token)?;
    log::info!(
        "Agent self-enrolled as {}; per-agent token saved",
        registration.id
    );
    Ok(parsed.agent_token)
}

fn on_start_service(state: &mut AgentState, client: &mut WsClient) -> Option<bool> {
    let task = state.db.get_current_task()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    if TestActionType::RestartHost != task.action {
        return None;
    }
    let mut task: AgentTaskResult = task.to_owned().into();
    task.end = now;
    task.result = Ok(());
    state.db.clean_current_task();
    if let Err(err) = client.send(agent_request_to_message(&AgentRequest::CompleteTask(task))) {
        log::error!("Cannot notify of completed task: {:?}", err);
        Some(false)
    } else {
        Some(true)
    }
}

fn send_logs(state: &mut AgentState, client: &mut WsClient) -> Result<(), tungstenite::Error> {
    loop {
        let log = match state.try_recv_app_log() {
            Some(v) => v,
            None => break,
        };
        client.send(agent_request_to_message(&AgentRequest::AppLog(log)))?;
    }
    loop {
        let log = match state.try_recv_log() {
            Some(v) => v,
            None => break,
        };
        client.send(agent_request_to_message(&AgentRequest::Log(log)))?;
    }
    Ok(())
}

fn read_messages(state: &mut AgentState, client: &mut WsClient) -> Result<(), tungstenite::Error> {
    loop {
        let a = match client.read() {
            Ok(v) => v,
            Err(e) => match e {
                tungstenite::Error::Io(io) => match io.kind() {
                    std::io::ErrorKind::TimedOut => return Ok(()),
                    std::io::ErrorKind::WouldBlock => return Ok(()),
                    _ => return Err(tungstenite::Error::Io(io)),
                },
                _ => return Err(e),
            },
        };
        // Any frame at all — including a Ping we don't otherwise act on — proves
        // the connection is still alive.
        state.mark_connection_alive();
        let res = match message_to_agent_response(a) {
            Some(v) => v,
            None => return Ok(()),
        };

        match res {
            AgentResponse::NextTask(task) => {
                // When switching to a different run, clear env vars set by the previous run
                // so they don't leak into the new run's actions.
                let prev_run_id = state.db.current_run_id().to_string();
                if !prev_run_id.is_empty() && prev_run_id != task.run_id {
                    for name in state.db.managed_env_vars().to_vec() {
                        std::env::remove_var(&name);
                    }
                    state.db.clear_managed_env_vars();
                }
                state.db.set_current_run_id(task.run_id.clone());

                // Apply run-specific context before executing the task so parameters,
                // variables, and custom actions are always correct for this run.
                // The dirty flag is flushed by the critical save inside set_current_task below.
                if let Some(ctx) = &task.scenario_context {
                    state.db.set_global_parameters(ctx.parameters.clone());
                    state.db.set_commands(ctx.custom_actions.clone());
                    state.db.set_global_variables(ctx.variables.clone());
                }
                cleanup_for_scene_transition(state, Some(&task));
                state.begin_scene_for_task(&task);
                log::info!(
                    "[trace:{}] Next action ({}): {:?}",
                    task.trace_id,
                    task.id,
                    task.action
                );
                state.db.set_current_task(Some(task));
            }
            AgentResponse::CleanTask => {
                // Abort any background action thread spawned by C1 before clearing task state,
                // so its result is not mistakenly consumed as belonging to the next task.
                state.clear_pending_action();
                cleanup_for_scene_transition(state, None);
                state.db.set_current_task(None);
            }
            AgentResponse::Parameters(v) => {
                state.db.set_global_parameters(v);
            }
            AgentResponse::CustomActions(v) => {
                state.db.set_commands(v);
            }
            AgentResponse::Stop => {
                log::info!("Request to stop agent");
                state.signal_shutdown(StopCommand::Stop);
            }
            AgentResponse::Variables(v) => {
                state.db.set_global_variables(v);
            }
            AgentResponse::RoleConfig(v) => {
                state.db.set_role_config(v);
            }
            AgentResponse::BuildTask(task) => {
                log::info!("Received build task: {}", task.name);
                let result = build_actions::execute_build(&task, state);
                client.send(agent_request_to_message(&AgentRequest::BuildResult(result)))?;
            }
            AgentResponse::VmDeprovision(req) => {
                log::info!("Server requested deprovision of VM: {}", req.vm_id);
                if let Ok(hv) = crate::hypervisor::detect_hypervisor() {
                    if let Err(e) = hv.deprovision(&req.vm_id) {
                        log::warn!("Deprovision of {} failed: {}", req.vm_id, e);
                    }
                }
                // Report updated status after deprovision
                send_vm_status(state, client)?;
            }
            AgentResponse::VmRestore(req) => {
                log::info!(
                    "Server requested restore of VM {} to snapshot {}",
                    req.vm_id,
                    req.snapshot_name
                );
                if let Ok(hv) = crate::hypervisor::detect_hypervisor() {
                    if let Err(e) = handle_vm_restore(&req, hv.as_ref()) {
                        log::warn!(
                            "Restore of {} to snapshot {} failed: {}",
                            req.vm_id,
                            req.snapshot_name,
                            e
                        );
                    }
                }
                // Report updated status after restore
                send_vm_status(state, client)?;
            }
            AgentResponse::Wait => {
                log::info!("No task to execute. Waiting...");
                send_logs(state, client)?;
                // VmSpawner agents periodically report their VM pool status
                if state.db.get_role_config().role
                    == moxidize_core::api::agent::AgentRole::VmSpawner
                {
                    let _ = send_vm_status(state, client);
                }
                // Short sleep — server pushes tasks immediately when available.
                std::thread::sleep(Duration::from_secs(3));
                break;
            }
        }
    }

    Ok(())
}

fn do_work(state: &mut AgentState, client: &mut WsClient) -> Result<(), tungstenite::Error> {
    let mut task = match state.db.get_current_task() {
        None => {
            let _ = client.send(agent_request_to_message(&AgentRequest::NextTask(
                state.state_hash(),
            )));
            return Ok(());
        }
        Some(v) => v.clone(),
    };
    if task.start == 0 {
        task.start = now_milliseconds();
        // M6: Update the shared atomic so WatchLog watcher threads attribute new log
        // lines to the current task, not the task that started the watcher.
        state
            .current_task_id
            .store(task.id, std::sync::atomic::Ordering::Relaxed);
        log::info!("Task to execute ({}) {:?}", task.id, task.action);
    }
    // execute_action returns Pending for long-running actions (Wait, Install, Download, Execute…).
    // In that case we save progress and let the main loop continue so the WS stays responsive.
    let action_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute_action(task.action.clone(), state, &mut task)
    }));
    match action_result {
        Err(_panic) => {
            log::error!(
                "Panic in execute_action for task {} — marking as failed",
                task.id
            );
            state.clear_pending_action();
            task.end = Some(now_milliseconds());
            task.result = Some(Err(MoxidizeError::Other(format!(
                "Panic in execute_action for task {}",
                task.id
            ))));
        }
        Ok(ActionResult::Pending) => {
            // Action still running or Wait not elapsed yet.
            if task_reached_max_duration(&task) {
                log::warn!("Max timeout reached for pending task: {}", task.id);
                state.clear_pending_action();
                task.end = Some(now_milliseconds());
                task.result = Some(Err(MoxidizeError::Other(format!(
                    "Error executing task {}: Timeout reached",
                    task.id
                ))));
            } else {
                state.db.update_current_task(task);
                return Ok(());
            }
        }
        Ok(ActionResult::Completed(Ok(_))) => {
            // RestartHost: don't report completion — the agent will send it after reboot.
            if task.action == moxidize_core::action::TestActionType::RestartHost {
                state.db.update_current_task(task);
                return Ok(());
            }
            task.end = Some(now_milliseconds());
            task.result = Some(Ok(()));
        }
        Ok(ActionResult::Completed(Err(err))) => {
            // L1: Cap retries so a tight failure loop can't run indefinitely.
            const MAX_TRIES: u32 = 10;
            let tries = state.increase_task_try();
            let permanent = err.is_permanent();
            let too_many_tries = tries >= MAX_TRIES;
            if permanent || task_reached_max_duration(&task) || too_many_tries {
                if permanent {
                    log::warn!(
                        "Task {} failed permanently after {tries} try(ies): {:?}",
                        task.id,
                        err
                    );
                } else if too_many_tries {
                    log::warn!(
                        "Task {} exceeded max {MAX_TRIES} retries: {:?}",
                        task.id,
                        err
                    );
                } else {
                    log::info!("Error executing task {} ({tries}): {:?}", task.id, err);
                }
                task.end = Some(now_milliseconds());
                task.result = Some(Err(MoxidizeError::Other(format!(
                    "Error executing task {} ({tries}): {:?}",
                    task.id, err
                ))));
            } else {
                log::debug!(
                    "Task {} ({:?}) transient error, retry {}/{MAX_TRIES}: {:?}",
                    task.id,
                    task.action,
                    tries,
                    err
                );
                state.db.update_current_task(task);
                return Ok(());
            }
        }
    };
    if task.result.is_some() {
        let msg = format!(
            "[trace:{}] Sent completed task ({}) {:?}",
            task.trace_id, task.id, task.action
        );
        client.send(agent_request_to_message(&AgentRequest::CompleteTask(
            task.into(),
        )))?;
        state.db.clean_current_task();
        state
            .current_task_id
            .store(u32::MAX, std::sync::atomic::Ordering::Relaxed);
        log::info!("{}", msg);
    } else {
        state.db.update_current_task(task);
    }
    Ok(())
}

fn task_reached_max_duration(task: &AgentTaskInternal) -> bool {
    (task.start + task.limit) - now_milliseconds() < 0
}

// Cleanup only happens on a genuine scene change or scenario end (CleanTask) —
// scoped to the whole scene, not the individual phase within it, so software
// installed in one phase survives into later phases of the same scene (e.g.
// Install -> ServiceIsRunning -> Uninstall) and is only torn down once the
// scene itself ends. Idle/Wait does NOT trigger cleanup because the current
// scene may still be active.
fn cleanup_for_scene_transition(
    state: &mut AgentState,
    next_task: Option<&moxidize_core::tasks::AgentTask>,
) {
    let should_cleanup = match next_task {
        Some(task) => state.should_cleanup_before_task(task),
        None => state.has_active_scene_execution(),
    };
    if !should_cleanup {
        return;
    }
    let Some(scene_execution) = state.take_scene_execution() else {
        return;
    };
    log::info!(
        "Cleaning tracked state for scene {}",
        scene_execution.key.scene_id
    );
    for tracked in scene_execution.installers {
        log::info!(
            "Uninstalling '{}' as part of scene cleanup",
            tracked.installer
        );
        match cleanup_tracked_installer(&tracked.installer) {
            Ok(()) => log::info!("Uninstalled '{}' (scene cleanup)", tracked.installer),
            Err(err) => log::warn!(
                "Best-effort uninstall failed for {}: {}",
                tracked.installer,
                err
            ),
        }
    }
    for managed_file in scene_execution.managed_files {
        if !managed_file.exists() {
            continue;
        }
        if let Err(err) = std::fs::remove_file(&managed_file) {
            log::warn!(
                "Best-effort file cleanup failed for {}: {}",
                managed_file.display(),
                err
            );
        }
    }
}

fn agent_request_to_message(action: &AgentRequest) -> tungstenite::Message {
    match serde_json::to_vec(action) {
        Ok(bytes) => tungstenite::Message::Binary(bytes),
        Err(e) => {
            log::error!("Failed to serialize AgentRequest: {}", e);
            tungstenite::Message::Binary(b"null".to_vec())
        }
    }
}

fn handle_vm_restore(
    req: &moxidize_core::api::agent::VmRestoreRequest,
    hv: &dyn crate::hypervisor::Hypervisor,
) -> moxidize_core::err::MoxidizeResult<()> {
    hv.restore(&req.vm_id, &req.snapshot_name)
}

fn send_vm_status(state: &AgentState, client: &mut WsClient) -> Result<(), tungstenite::Error> {
    use moxidize_core::api::agent::{ActiveVm, VmStatusReport};
    let (active_vms, max_capacity) = match crate::hypervisor::detect_hypervisor() {
        Ok(hv) => {
            let vms: Vec<ActiveVm> = hv
                .list_vms()
                .unwrap_or_default()
                .into_iter()
                .map(|info| ActiveVm::from(info))
                .collect();
            let cap = hv.max_capacity();
            (vms, cap)
        }
        Err(_) => (vec![], 0),
    };
    let report = VmStatusReport {
        active_vms,
        max_capacity,
    };
    client.send(agent_request_to_message(&AgentRequest::VmStatus(report)))
}

fn message_to_agent_response(message: Message) -> Option<AgentResponse> {
    match message {
        tungstenite::Message::Text(v) => serde_json::from_str(&v)
            .map_err(|e| {
                log::warn!("Failed to parse server message ({} bytes): {e}", v.len());
            })
            .ok(),
        tungstenite::Message::Binary(v) => serde_json::from_slice(&v)
            .map_err(|e| {
                log::warn!("Failed to parse server message ({} bytes): {e}", v.len());
            })
            .ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn should_call_hypervisor_restore_on_vm_restore_response() {
        use crate::hypervisor::{Hypervisor, VmInfo};
        use moxidize_core::{
            api::agent::{VmRestoreRequest, VmStatus},
            err::MoxidizeResult,
        };
        use std::sync::Mutex;

        #[derive(Default)]
        struct FakeHypervisor {
            restore_calls: Mutex<Vec<(String, String)>>,
        }

        impl Hypervisor for FakeHypervisor {
            fn list_vms(&self) -> MoxidizeResult<Vec<VmInfo>> {
                Ok(vec![])
            }
            fn provision(&self, _template_id: &str) -> MoxidizeResult<VmInfo> {
                Err(MoxidizeError::Other("not used in this test".into()))
            }
            fn deprovision(&self, _vm_id: &str) -> MoxidizeResult<()> {
                Ok(())
            }
            fn vm_status(&self, _vm_id: &str) -> MoxidizeResult<VmStatus> {
                Ok(VmStatus::Ready)
            }
            fn available_capacity(&self) -> u32 {
                0
            }
            fn max_capacity(&self) -> u32 {
                0
            }
            fn snapshot(&self, _vm_id: &str, _snapshot_name: &str) -> MoxidizeResult<()> {
                Ok(())
            }
            fn restore(&self, vm_id: &str, snapshot_name: &str) -> MoxidizeResult<()> {
                self.restore_calls
                    .lock()
                    .unwrap()
                    .push((vm_id.to_string(), snapshot_name.to_string()));
                Ok(())
            }
        }

        let hv = FakeHypervisor::default();
        let req = VmRestoreRequest {
            vm_id: "vm-1".into(),
            snapshot_name: "golden".into(),
        };

        let result = handle_vm_restore(&req, &hv);

        assert!(result.is_ok());
        assert_eq!(
            *hv.restore_calls.lock().unwrap(),
            vec![("vm-1".to_string(), "golden".to_string())]
        );
    }

    #[test]
    fn should_return_error_within_timeout_when_address_is_unreachable() {
        // 192.0.2.1 is TEST-NET-1 (RFC 5737): reserved for documentation, never
        // routable, so it reliably reproduces a stalled/black-holed connect.
        let timeout = Duration::from_millis(500);
        let start = Instant::now();
        let result = connect_with_timeout("192.0.2.1", "9", timeout);
        let elapsed = start.elapsed();

        assert!(
            result.is_err(),
            "connect to a non-routable address should fail, not succeed"
        );
        assert!(
            elapsed < timeout + Duration::from_secs(2),
            "connect_with_timeout blocked for {:?}, expected to return within ~{:?}",
            elapsed,
            timeout
        );
    }
}
