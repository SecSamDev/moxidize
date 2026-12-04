use actix::{Actor, Addr, AsyncContext, Handler, StreamHandler};
use actix_web_actors::ws;
use moxidize_core::api::user_actions::{
    CreateScenario, QuickRunConfig, StartScenario, UserAction, UserActionResponse,
};
use moxidize_core::api::{auth::PrincipalRole, ReloadOutcome, TestingReport};
use moxidize_core::err::{MoxidizeError, MoxidizeResult};

use crate::{
    domains::connection::{
        AgentAppLog, AgentCompletionUpdate, AgentLog, ConnectAppLog, ConnectAppLogById, ConnectLog,
        ConnectLogByAgent, DisconnectAppLog, DisconnectLog,
    },
    state::ServerState,
};

use super::logs::LogServer;
pub struct UserConnection {
    pub(crate) addr: Addr<LogServer>,
    pub(crate) state: ServerState,
    pub(crate) id: String,
    /// What the session token the user connected with is allowed to do.
    pub(crate) role: PrincipalRole,
}

impl UserConnection {
    pub fn new(id: String, role: PrincipalRole, state: ServerState, addr: Addr<LogServer>) -> Self {
        Self {
            id,
            addr,
            state,
            role,
        }
    }
}

/// The role an action needs, matching what the REST endpoint for the same thing asks.
fn required_role(action: &UserAction) -> PrincipalRole {
    match action {
        UserAction::ReloadScenarios | UserAction::BackupDB(_) | UserAction::RemoveAgent(_) => {
            PrincipalRole::Admin
        }
        _ => PrincipalRole::Tester,
    }
}

/// The action's name without its payload, which can hold parameters and credentials.
fn action_name(action: &UserAction) -> String {
    let text = format!("{action:?}");
    text.split(['(', ' ', '{'])
        .next()
        .unwrap_or_default()
        .to_string()
}

fn report_response(res: MoxidizeResult<TestingReport>) -> UserActionResponse {
    match res {
        Ok(report) => UserActionResponse::Report(report),
        Err(e) => {
            log::warn!("generating the report failed: {e}");
            UserActionResponse::Error(format!("report failed: {e}"))
        }
    }
}

fn reload_response(res: MoxidizeResult<ReloadOutcome>) -> UserActionResponse {
    match res {
        Ok(outcome) => UserActionResponse::ReloadScenarios(outcome),
        Err(e) => {
            log::warn!("reload_scenarios failed: {e}");
            UserActionResponse::Error(format!("reload failed: {e}"))
        }
    }
}

impl Actor for UserConnection {
    type Context = ws::WebsocketContext<Self>;
}

impl Handler<AgentLog> for UserConnection {
    type Result = ();

    fn handle(&mut self, msg: AgentLog, ctx: &mut Self::Context) -> Self::Result {
        let res = UserActionResponse::Logs(msg.0);
        match serde_json::to_vec(&res) {
            Ok(bin) => ctx.binary(bin),
            Err(e) => log::warn!("Failed to serialize AgentLog response: {e}"),
        }
    }
}
impl Handler<AgentAppLog> for UserConnection {
    type Result = ();

    fn handle(&mut self, msg: AgentAppLog, ctx: &mut Self::Context) -> Self::Result {
        let res = UserActionResponse::AppLogs(msg.0);
        match serde_json::to_vec(&res) {
            Ok(bin) => ctx.binary(bin),
            Err(e) => log::warn!("Failed to serialize AgentAppLog response: {e}"),
        }
    }
}

impl Handler<AgentCompletionUpdate> for UserConnection {
    type Result = ();

    fn handle(&mut self, msg: AgentCompletionUpdate, ctx: &mut Self::Context) -> Self::Result {
        let res = UserActionResponse::AgentCompletion((msg.completed, msg.total));
        match serde_json::to_vec(&res) {
            Ok(bin) => ctx.binary(bin),
            Err(e) => log::warn!("Failed to serialize AgentCompletion response: {e}"),
        }
    }
}

impl StreamHandler<Result<ws::Message, ws::ProtocolError>> for UserConnection {
    fn finished(&mut self, _ctx: &mut Self::Context) {
        self.addr.do_send(DisconnectLog {
            id: self.id.clone(),
        });
    }

    fn handle(&mut self, msg: Result<ws::Message, ws::ProtocolError>, ctx: &mut Self::Context) {
        let data = match &msg {
            Ok(ws::Message::Text(text)) => process_user_message(text.as_bytes()),
            Ok(ws::Message::Binary(bin)) => process_user_message(bin),
            Ok(ws::Message::Ping(payload)) => {
                ctx.pong(payload);
                return;
            }
            Ok(ws::Message::Pong(_) | ws::Message::Nop | ws::Message::Continuation(_)) => return,
            _ => {
                ctx.close(None);
                return;
            }
        };
        let data = match data {
            Some(v) => v,
            None => return,
        };
        log::info!("Received action {} from {}", action_name(&data), self.id);
        let needed = required_role(&data);
        if !self.role.satisfies(needed) {
            log::warn!("{} may not run {}", self.id, action_name(&data));
            match serde_json::to_vec(&UserActionResponse::Error(format!(
                "this action needs the {needed:?} role"
            ))) {
                Ok(bin) => ctx.binary(bin),
                Err(e) => log::warn!("Failed to serialize user action response: {e}"),
            }
            return;
        }

        let res = match data {
            UserAction::AgentLogsAll => {
                let upd = ctx.address().recipient();
                let addr = ctx.address().recipient();
                self.addr.do_send(ConnectLog {
                    addr,
                    upd,
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::AgentLogs(s) => {
                let upd = ctx.address().recipient();
                let addr = ctx.address().recipient();
                self.addr.do_send(ConnectLogByAgent {
                    addr,
                    upd,
                    agent: s.agent,
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::AppLogs(s) => {
                let addr = ctx.address().recipient();
                self.addr.do_send(ConnectAppLogById {
                    addr,
                    agent: s.agent,
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::AppLogsAll => {
                let addr = ctx.address();
                self.addr.do_send(ConnectAppLog {
                    addr: addr.recipient(),
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::StopAgentLogs => {
                self.addr.do_send(DisconnectLog {
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::StopAppLogs => {
                self.addr.do_send(DisconnectAppLog {
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::NoLogs => {
                self.addr.do_send(DisconnectLog {
                    id: self.id.clone(),
                });
                self.addr.do_send(DisconnectAppLog {
                    id: self.id.clone(),
                });
                return;
            }
            UserAction::Report(run_id) => generate_report(run_id, &self.state),
            UserAction::BackupDB(v) => backup_db(v, &self.state),
            UserAction::StartScenario(v) => start_scenario(v, &self.state, &self.id),
            UserAction::StartScenarioAllLabs(v) => {
                start_scenario_all_labs(v, &self.state, &self.id)
            }
            UserAction::QuickRun(cfg) => quick_run(cfg, &self.state, &self.id),
            UserAction::StopScenario => stop_scenario(&self.state, &self.id),
            UserAction::StopRun(run_id) => stop_run(run_id, &self.state, &self.id),
            UserAction::StopStaleRuns(secs) => stop_stale_runs(secs, &self.state, &self.id),
            UserAction::ListRuns => list_runs(&self.state),
            UserAction::EnumerateScenarios => list_scenarios(&self.state),
            UserAction::EnumerateProfiles => Some(UserActionResponse::EnumerateProfiles(
                self.state.services.list_profiles(),
            )),
            UserAction::EnumerateTestingScenarios => list_testing_scenarios(&self.state),
            UserAction::EnumerateAgents => list_agents(&self.state),
            UserAction::RemoveAgent(agent_id) => remove_agent(agent_id, &self.state),
            UserAction::CreateScenario(v) => create_scenario(v, &self.state),
            UserAction::ReloadScenarios => reload_scenarios(&self.state),
            UserAction::ResyncTestingScenario(id) => resync_testing_scenario(id, &self.state),
            _ => return,
        };
        if let Some(res) = res {
            match serde_json::to_vec(&res) {
                Ok(bin) => ctx.binary(bin),
                Err(e) => log::warn!("Failed to serialize user action response: {e}"),
            }
        }
    }
}

fn backup_db(location: String, state: &ServerState) -> Option<UserActionResponse> {
    let res = state.services.backup_db(&location);
    Some(UserActionResponse::BackupDB(res))
}
fn create_scenario(create: CreateScenario, state: &ServerState) -> Option<UserActionResponse> {
    let res = state
        .services
        .create_testing_scenario(create.id, &create.base_id);
    Some(UserActionResponse::CreateScenario(res))
}

fn not_allowed_to_stop() -> MoxidizeError {
    MoxidizeError::Unauthorized(
        "only the user who started the run or an admin can stop it".to_string(),
    )
}

fn stop_run(run_id: String, state: &ServerState, user: &str) -> Option<UserActionResponse> {
    let res = if state.may_stop_run(&run_id, user, state.is_admin_user(user)) {
        state.services.stop_run(&run_id)
    } else {
        log::warn!("{user} tried to stop run {run_id} started by someone else");
        Err(not_allowed_to_stop())
    };
    Some(UserActionResponse::StopRun(res))
}
fn stop_stale_runs(
    older_than_secs: u64,
    state: &ServerState,
    user: &str,
) -> Option<UserActionResponse> {
    let now = crate::utils::now_milliseconds();
    let admin = state.is_admin_user(user);
    let mut stopped = Vec::new();
    let mut res = Ok(());
    for run in state.services.list_run_summaries() {
        let stale = run.state == moxidize_core::api::run::RunState::Running
            && run.started_at > 0
            && now - run.started_at >= (older_than_secs as i64).saturating_mul(1_000);
        if !stale || !state.may_stop_run(&run.run_id, user, admin) {
            continue;
        }
        match state.services.stop_run(&run.run_id) {
            Ok(()) => stopped.push(run.run_id),
            Err(e) => res = Err(e),
        }
    }
    Some(UserActionResponse::StopStaleRuns(res.map(|()| stopped)))
}
fn list_runs(state: &ServerState) -> Option<UserActionResponse> {
    let runs = state.services.list_run_summaries();
    Some(UserActionResponse::ListRuns(runs))
}
fn stop_scenario(state: &ServerState, user: &str) -> Option<UserActionResponse> {
    let res = if state.may_stop_all_runs(user, state.is_admin_user(user)) {
        state.services.stop_testing_scenario()
    } else {
        log::warn!("{user} tried to stop runs started by someone else");
        Err(not_allowed_to_stop())
    };
    Some(UserActionResponse::StopScenario(res))
}
fn start_scenario(
    scenario: StartScenario,
    state: &ServerState,
    user: &str,
) -> Option<UserActionResponse> {
    let res = if scenario.ignore_fresh {
        state
            .services
            .start_scenario_ignoring_fresh(scenario.id, scenario.lab, scenario.profiles)
    } else if scenario.profiles.is_empty() {
        state
            .services
            .start_scenario_with_lab(scenario.id, scenario.lab)
    } else {
        state
            .services
            .start_scenario_with_profiles(scenario.id, scenario.lab, scenario.profiles)
    };
    if let Ok(run_id) = &res {
        state.services.set_run_owner(run_id, user);
    }
    Some(UserActionResponse::StartScenario(res))
}
fn start_scenario_all_labs(
    scenario: String,
    state: &ServerState,
    user: &str,
) -> Option<UserActionResponse> {
    let res = state.services.start_scenario_all_labs(scenario);
    if let Ok(run_ids) = &res {
        for run_id in run_ids {
            state.services.set_run_owner(run_id, user);
        }
    }
    Some(UserActionResponse::StartScenarioAllLabs(res))
}
fn quick_run(
    config: QuickRunConfig,
    state: &ServerState,
    user: &str,
) -> Option<UserActionResponse> {
    let res = state.services.quick_run(config);
    if let Ok(run_id) = &res {
        state.services.set_run_owner(run_id, user);
    }
    Some(UserActionResponse::QuickRunStarted(res))
}
fn list_scenarios(state: &ServerState) -> Option<UserActionResponse> {
    let scenarios = state.services.list_scenarios();
    Some(UserActionResponse::EnumerateScenarios(scenarios))
}
fn list_testing_scenarios(state: &ServerState) -> Option<UserActionResponse> {
    let scenarios = state.services.list_testing_scenarios();
    Some(UserActionResponse::EnumerateTestingScenarios(scenarios))
}
fn generate_report(run_id: Option<String>, state: &ServerState) -> Option<UserActionResponse> {
    Some(report_response(
        state.services.generate_report(run_id.as_deref()),
    ))
}

fn resync_testing_scenario(id: String, state: &ServerState) -> Option<UserActionResponse> {
    let res = state.services.resync_testing_scenario(&id);
    Some(UserActionResponse::ResyncTestingScenario(res))
}

fn reload_scenarios(state: &ServerState) -> Option<UserActionResponse> {
    Some(reload_response(state.services.reload_file_scenarios()))
}

fn process_user_message(msg: &[u8]) -> Option<UserAction> {
    serde_json::from_slice(msg)
        .map_err(|e| {
            log::warn!("Failed to parse user message ({} bytes): {e}", msg.len());
        })
        .ok()
}
fn list_agents(state: &ServerState) -> Option<UserActionResponse> {
    let scenarios = state.services.list_agents();
    Some(UserActionResponse::EnumerateAgents(scenarios))
}

fn remove_agent(agent_id: String, state: &ServerState) -> Option<UserActionResponse> {
    let result = state.services.remove_agent(&agent_id);
    Some(UserActionResponse::RemoveAgent(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_require_admin_for_the_actions_that_rest_reserves_for_admins() {
        for action in [
            UserAction::ReloadScenarios,
            UserAction::BackupDB("/tmp/x".into()),
            UserAction::RemoveAgent("a".into()),
        ] {
            assert_eq!(required_role(&action), PrincipalRole::Admin, "{action:?}");
        }
        assert_eq!(required_role(&UserAction::ListRuns), PrincipalRole::Tester);
        assert!(PrincipalRole::Admin.satisfies(PrincipalRole::Tester));
        assert!(!PrincipalRole::Tester.satisfies(PrincipalRole::Admin));
    }

    #[test]
    fn should_keep_a_non_tester_api_key_from_doing_anything_as_a_user() {
        // Such keys can now open the user websocket; every action still refuses them.
        for role in [
            PrincipalRole::Builder,
            PrincipalRole::VmSpawner,
            PrincipalRole::VersionDetector,
        ] {
            assert!(
                !role.satisfies(required_role(&UserAction::ListRuns)),
                "{role:?}"
            );
        }
    }

    #[test]
    fn should_name_an_action_without_its_payload() {
        let action = UserAction::BackupDB("secret-location".into());
        assert_eq!(action_name(&action), "BackupDB");
        assert_eq!(action_name(&UserAction::ListRuns), "ListRuns");
    }

    #[test]
    fn should_answer_a_failed_report_or_reload_with_an_error() {
        let failed = MoxidizeError::Other("boom".into());
        assert!(matches!(
            report_response(Err(failed)),
            UserActionResponse::Error(m) if m.contains("boom")
        ));
        let failed = MoxidizeError::Other("bad yaml".into());
        assert!(matches!(
            reload_response(Err(failed)),
            UserActionResponse::Error(m) if m.contains("bad yaml")
        ));
    }
}
