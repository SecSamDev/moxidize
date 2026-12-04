use std::{fs::File, io::Write};

use actix::{Actor, ActorContext, Addr, AsyncContext, Handler, Message, StreamHandler};
use actix_web_actors::ws;
use moxidize_core::api::{
    agent::{AgentRequest, AgentResponse, ConnectAgent},
    Log,
};

use crate::{
    domains::connection::{AgentAppLog, AgentCompletionUpdate, AgentLog},
    state::{AgentRegistry, ServerState, TryDispatchSender},
};

use super::logs::LogServer;

/// Sent to an `AgentConnection` actor to make it immediately check for a
/// pending task and push it over the WebSocket, skipping the poll cycle.
pub struct TryDispatch;
impl Message for TryDispatch {
    type Result = ();
}

pub struct AgentConnection {
    pub(crate) addr: Addr<LogServer>,
    pub(crate) id: String,
    pub(crate) state: ServerState,
    pub(crate) log: Option<File>,
    /// Registered with the services when the connection starts, so a connection that
    /// replaces an older one is registered after the older one let go.
    info: Option<ConnectAgent>,
    /// This connection's entry in the agent registry, set when it starts.
    sender: Option<TryDispatchSender>,
}

/// Takes `id` out of the registry, but only while the entry is still this
/// connection's. When an agent reconnects, the old connection stops after the new one
/// has registered, and must not remove the new one.
fn release_registry(registry: &AgentRegistry, id: &str, mine: &TryDispatchSender) -> bool {
    let mut registry = registry.lock().unwrap_or_else(|e| e.into_inner());
    match registry.get(id) {
        Some(current) if current.same_connection(mine) => {
            registry.remove(id);
            true
        }
        _ => false,
    }
}

impl Actor for AgentConnection {
    type Context = ws::WebsocketContext<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        if let Some(info) = self.info.take() {
            self.state.services.register_new_agent(info);
        }
        self.state.services.record_agent_heartbeat(&self.id);
        if let Some(config) = self.state.services.get_agent_role_config(&self.id) {
            match serde_json::to_vec(&AgentResponse::RoleConfig(config)) {
                Ok(bin) => ctx.binary(bin),
                Err(e) => log::warn!("Failed to serialize RoleConfig: {e}"),
            }
        }
        // Register this actor so the server can push tasks without waiting for a poll.
        let addr = ctx.address();
        let sender = TryDispatchSender::new(move || {
            addr.do_send(TryDispatch);
        });
        self.state
            .agent_registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(self.id.clone(), sender.clone());
        self.sender = Some(sender);
        // M4: Send a WebSocket ping every 30 s so NAT/load-balancer idle timeouts don't
        // silently drop the connection during long-running tasks.
        ctx.run_interval(std::time::Duration::from_secs(30), |_act, ctx| {
            ctx.ping(b"");
        });
    }

    fn stopped(&mut self, _ctx: &mut Self::Context) {
        let Some(mine) = &self.sender else { return };
        if release_registry(&self.state.agent_registry, &self.id, mine) {
            self.state.services.unregister_agent(&self.id);
        }
    }
}

/// Push a task to all currently-idle RunExecutor agents.
pub(crate) fn push_to_idle_agents(state: &ServerState) {
    let idle_ids = state.services.get_idle_executor_agent_ids();
    if idle_ids.is_empty() {
        return;
    }
    let registry = state
        .agent_registry
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for id in &idle_ids {
        if let Some(sender) = registry.get(id) {
            sender.send();
        }
    }
}

impl Handler<TryDispatch> for AgentConnection {
    type Result = ();

    fn handle(&mut self, _msg: TryDispatch, ctx: &mut Self::Context) {
        // Only RunExecutor agents receive pushed tasks via this path.
        if self.state.services.is_builder_agent(&self.id)
            || self.state.services.is_vm_spawner(&self.id)
        {
            return;
        }
        // Do not push if the agent already has a reserved (in-flight) task —
        // that would overwrite its active task.
        if self.state.services.agent_has_reserved_task(&self.id) {
            return;
        }
        if let Some(task) = self.state.services.get_next_task_for_agent(&self.id) {
            match serde_json::to_vec(&AgentResponse::NextTask(task)) {
                Ok(bin) => ctx.binary(bin),
                Err(e) => log::error!("Failed to serialize NextTask: {e} — task was dropped"),
            }
        }
    }
}

/// `agent-<id>.log`. The id comes from the agent, so it is reduced to file-name-safe
/// characters.
pub(crate) fn agent_log_file_name(agent_id: &str) -> String {
    format!(
        "agent-{}.log",
        crate::services::evidence::safe_component(agent_id)
    )
}

/// File for lines streamed by a `WatchLog` task. `app` is the *path* of the watched
/// file (`/var/log/x/endpoint.log`, `C:\\ProgramData\\...`), which cannot be used in a
/// file name as is.
pub(crate) fn app_log_file_name(agent_id: &str, task: u32, app: &str) -> String {
    let safe = |s: &str| crate::services::evidence::safe_component(s);
    // The directory part is dropped: it adds nothing but length.
    let base = app.rsplit(['/', '\\']).next().unwrap_or(app);
    format!(
        "agent-{}-task-{}-app-{}.log",
        safe(agent_id),
        task,
        safe(base)
    )
}

impl AgentConnection {
    pub fn new(info: ConnectAgent, state: ServerState) -> Self {
        let id = info.id.clone();
        let log_path = state.log_dir.join(agent_log_file_name(&id));
        let log = match std::fs::File::options()
            .append(true)
            .write(true)
            .truncate(false)
            .create(true)
            .open(&log_path)
        {
            Ok(f) => Some(f),
            Err(e) => {
                log::warn!("Could not open agent log '{}': {}", log_path.display(), e);
                None
            }
        };
        Self {
            addr: state.log_server.clone(),
            id,
            state,
            log,
            info: Some(info),
            sender: None,
        }
    }
    fn write_log_to_file(&mut self, log: &str) {
        if let Some(file) = &mut self.log {
            let _ = file.write_all(log.as_bytes());
        }
    }
    fn write_app_log_to_file(&mut self, task: u32, app: &str, log: &str) {
        let log_path = self
            .state
            .log_dir
            .join(app_log_file_name(&self.id, task, app));
        match std::fs::File::options()
            .append(true)
            .write(true)
            .truncate(false)
            .create(true)
            .open(&log_path)
        {
            Ok(mut file) => {
                let _ = file.write_all(log.as_bytes());
            }
            Err(e) => log::warn!("Could not open app log '{}': {}", log_path.display(), e),
        }
    }
}

impl StreamHandler<Result<ws::Message, ws::ProtocolError>> for AgentConnection {
    fn handle(&mut self, msg: Result<ws::Message, ws::ProtocolError>, ctx: &mut Self::Context) {
        let data = match &msg {
            Ok(ws::Message::Text(text)) => process_agent_message(text.as_bytes()),
            Ok(ws::Message::Binary(bin)) => process_agent_message(bin),
            Ok(ws::Message::Ping(bytes)) => {
                self.state.services.record_agent_heartbeat(&self.id);
                ctx.pong(bytes);
                return;
            }
            Ok(ws::Message::Pong(_)) => {
                // Reply to our own keepalive ping (`started`, every 30s). This is the
                // only traffic a healthy agent may produce while a long-running task
                // (limit up to several minutes) is in flight, so it must count as
                // liveness — otherwise `evict_stale_agents`'s 120s timeout fires on a
                // perfectly healthy connection and the agent stops receiving tasks.
                self.state.services.record_agent_heartbeat(&self.id);
                return;
            }
            Ok(ws::Message::Close(reason)) => {
                ctx.close(reason.clone());
                ctx.stop();
                return;
            }
            _ => {
                ctx.close(None);
                return;
            }
        };
        let data = match data {
            Some(v) => v,
            None => return,
        };
        // Record liveness on every inbound message
        self.state.services.record_agent_heartbeat(&self.id);
        match data {
            AgentRequest::Log(log) => {
                self.write_log_to_file(&log);
                self.addr.do_send(AgentLog(Log {
                    agent: self.id.clone(),
                    msg: log,
                }));
            }
            AgentRequest::AppLog(log) => {
                if let Some(task_id) = log.task_id {
                    self.write_app_log_to_file(task_id, &log.file, &log.msg);
                }
                self.addr.do_send(AgentAppLog(log));
            }
            AgentRequest::CompleteTask(task) => {
                self.addr.do_send(AgentCompletionUpdate {
                    agent: self.id.clone(),
                    completed: task.id,
                    total: self.state.services.total_tasks_in_run(&task.run_id),
                });
                self.state.services.set_task_as_executed(task);
                // Push the next task to this agent immediately — no need to wait for a poll.
                if let Some(next_task) = self.state.services.get_next_task_for_agent(&self.id) {
                    match serde_json::to_vec(&AgentResponse::NextTask(next_task)) {
                        Ok(bin) => ctx.binary(bin),
                        Err(e) => {
                            log::error!("Failed to serialize NextTask: {e} — task was dropped")
                        }
                    }
                }
                // Also wake other idle agents; completing a task may unblock work for them.
                push_to_idle_agents(&self.state);
            }
            AgentRequest::VersionReport(report) => {
                match self.state.services.report_agent_versions(&self.id, report) {
                    Ok(accepted) => {
                        if !accepted.is_empty() {
                            log::info!("Stored {} versions from {}", accepted.len(), self.id);
                        }
                    }
                    Err(err) => {
                        log::warn!("Cannot process version report from {}: {}", self.id, err);
                    }
                }
            }
            AgentRequest::HeartBeat => {}
            AgentRequest::BuildResult(result) => {
                log::info!(
                    "Build result from {}: name={} success={}",
                    self.id,
                    result.name,
                    result.success
                );
                self.state.services.register_build_result(result);
            }
            AgentRequest::VmStatus(report) => {
                log::info!(
                    "VM status from {}: {} active / {} max",
                    self.id,
                    report.active_vms.len(),
                    report.max_capacity
                );
                self.state.services.update_vm_pool(&self.id, report);
            }
            AgentRequest::NextTask(_hash) => {
                // Builder agents receive BuildTask, not the normal AgentTask flow
                if self.state.services.is_builder_agent(&self.id) {
                    match self.state.services.next_build_task_for_agent(&self.id) {
                        Some(build_task) => {
                            match serde_json::to_vec(&AgentResponse::BuildTask(build_task)) {
                                Ok(bin) => ctx.binary(bin),
                                Err(e) => log::warn!("Failed to serialize BuildTask: {e}"),
                            }
                        }
                        None => match serde_json::to_vec(&AgentResponse::Wait) {
                            Ok(bin) => ctx.binary(bin),
                            Err(e) => log::warn!("Failed to serialize Wait: {e}"),
                        },
                    }
                    return;
                }
                // VmSpawner agents: check for pending restores/deprovisions first, then normal spawn tasks
                if self.state.services.is_vm_spawner(&self.id) {
                    if let Some(restore) = self.state.services.next_restore_for_spawner(&self.id) {
                        match serde_json::to_vec(&AgentResponse::VmRestore(restore)) {
                            Ok(bin) => ctx.binary(bin),
                            Err(e) => log::warn!("Failed to serialize VmRestore: {e}"),
                        }
                        return;
                    }
                    if let Some(deprovision) =
                        self.state.services.next_deprovision_for_spawner(&self.id)
                    {
                        match serde_json::to_vec(&AgentResponse::VmDeprovision(deprovision)) {
                            Ok(bin) => ctx.binary(bin),
                            Err(e) => log::warn!("Failed to serialize VmDeprovision: {e}"),
                        }
                        return;
                    }
                }

                match self.state.services.get_next_task_for_agent(&self.id) {
                    Some(task) => match serde_json::to_vec(&AgentResponse::NextTask(task)) {
                        Ok(bin) => ctx.binary(bin),
                        Err(e) => {
                            log::error!("Failed to serialize NextTask: {e} — task was dropped")
                        }
                    },
                    None => {
                        let (response, name) = if self.state.services.take_run_cleanup(&self.id) {
                            (AgentResponse::CleanTask, "CleanTask")
                        } else {
                            (AgentResponse::Wait, "Wait")
                        };
                        match serde_json::to_vec(&response) {
                            Ok(bin) => ctx.binary(bin),
                            Err(e) => log::warn!("Failed to serialize {name}: {e}"),
                        }
                    }
                }
            }
        }
    }
}

fn process_agent_message(msg: &[u8]) -> Option<AgentRequest> {
    serde_json::from_slice(msg)
        .map_err(|e| {
            log::warn!("Failed to parse agent message ({} bytes): {e}", msg.len());
        })
        .ok()
}

#[cfg(test)]
mod log_name_tests {
    use super::*;

    #[test]
    fn watched_paths_become_plain_file_names() {
        assert_eq!(
            app_log_file_name("a1", 3, "/var/log/myapp/endpoint.log"),
            "agent-a1-task-3-app-endpoint.log.log"
        );
        assert_eq!(
            app_log_file_name("a1", 3, "C:\\ProgramData\\myapp\\endpoint.log"),
            "agent-a1-task-3-app-endpoint.log.log"
        );
    }

    #[test]
    fn nothing_the_agent_sends_can_leave_the_log_directory() {
        for name in [
            app_log_file_name("../../etc", 1, "../../../shadow"),
            app_log_file_name("a/b", 1, "x"),
            agent_log_file_name("../../x"),
            agent_log_file_name("a\\b"),
        ] {
            assert!(!name.contains('/') && !name.contains('\\'), "{name}");
            assert!(
                std::path::Path::new(&name).components().count() == 1,
                "{name}"
            );
        }
    }

    #[test]
    fn ordinary_agent_ids_are_unchanged() {
        assert_eq!(
            agent_log_file_name("3f2a9c1e-0b4d-4e7a-9c11-aa22bb33cc44"),
            "agent-3f2a9c1e-0b4d-4e7a-9c11-aa22bb33cc44.log"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[test]
    fn should_not_release_a_registry_entry_that_a_newer_connection_replaced() {
        let registry: AgentRegistry = Arc::new(Mutex::new(BTreeMap::new()));
        let old = TryDispatchSender::new(|| {});
        let new = TryDispatchSender::new(|| {});
        registry.lock().unwrap().insert("a".into(), old.clone());
        registry.lock().unwrap().insert("a".into(), new.clone());

        assert!(!release_registry(&registry, "a", &old));
        assert!(registry.lock().unwrap().contains_key("a"));
        assert!(release_registry(&registry, "a", &new));
        assert!(!registry.lock().unwrap().contains_key("a"));
    }
}
