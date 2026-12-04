//! Evaluation of `HttpRequest` / `HttpResponse` expectations for active runs.
//!
//! These tasks are never dispatched to an agent. They sit in the run's phase queue so
//! a phase waits for them, and the server resolves them from the traffic the proxy
//! observed: when an exchange arrives, and on the lifecycle tick for deadlines.
use std::collections::BTreeSet;

use moxidize_core::{
    action::TestActionType, err::MoxidizeError, tasks::AgentTask, tasks::AgentTaskResult,
};

use super::{
    matching::{has_task_result, is_expectation, is_server_action},
    traffic::TrafficBuffer,
    ProductionService,
};
use crate::{
    repository::memory::{ActiveRun, Database, RunState},
    services::expectations::{
        evaluate_cached, text_param, CheckCache, Expectation, ExpectationResult, ObservedExchange,
        Outcome, Verdict,
    },
    services::mock::{clear_names, MockRule},
};

/// The machine whose copy `task` is (hostname when the agent is known, else its id); `None` for a
/// task that is not pinned to one machine, whose rules then belong to the whole run.
fn machine_of(
    hostnames: &std::collections::BTreeMap<String, String>,
    task: &AgentTask,
) -> Option<String> {
    let id = task.required_agent_id.as_ref()?;
    Some(hostnames.get(id).cloned().unwrap_or_else(|| id.clone()))
}

/// Applies an `HttpMock` / `HttpMockClear` task to the run's rules. It resolves at once:
/// the phase is only there to say when the backend's behaviour changes.
fn apply_mock_task(db: &mut Database, run_id: &str, task: &AgentTask) -> Verdict {
    let fail = |message: String| {
        Verdict::Fail(Outcome {
            message,
            ..Default::default()
        })
    };
    // The machine a broadcast copy of the task belongs to, by hostname (an agent id changes when
    // a VM re-enrols), looked up before the run is borrowed.
    let db_agents: std::collections::BTreeMap<String, String> = db
        .agents
        .iter()
        .chain(db.registered_agents.iter())
        .map(|(id, a)| (id.clone(), a.hostname.clone()))
        .collect();
    let Some(run) = db.runs.get_mut(run_id) else {
        return fail("the run is gone".into());
    };
    let name = text_param(task, "rule_name")
        .ok()
        .flatten()
        .unwrap_or_default();
    let message = match task.action {
        TestActionType::HttpMock => match MockRule::from_task(task, &name) {
            Ok(mut rule) => {
                rule.agent = machine_of(&db_agents, task);
                let message = format!("mock rule '{}' is active", rule.name);
                run.mocks.install(rule);
                message
            }
            Err(e) => return fail(format!("invalid mock rule '{name}': {e}")),
        },
        _ => match clear_names(task) {
            Ok(names) => {
                run.mocks
                    .clear(&names, machine_of(&db_agents, task).as_deref());
                if names.is_empty() {
                    "all mock rules cleared".to_string()
                } else {
                    format!("mock rule(s) cleared: {}", names.join(", "))
                }
            }
            Err(e) => return fail(format!("invalid HttpMockClear '{name}': {e}")),
        },
    };
    Verdict::Pass(Outcome {
        message,
        ..Default::default()
    })
}

/// Server tasks that may be resolved now and have no result yet: those of the run's active
/// scene and phase, and a machine's own ones once its lane has reached them.
fn open_server_tasks(run: &ActiveRun) -> Vec<AgentTask> {
    let cursors = crate::services::progress::Cursors::of(run);
    run.scenario
        .tasks
        .iter()
        .filter(|t| {
            is_server_action(&t.action) && !has_task_result(run, t.id) && cursors.is_open(t)
        })
        .cloned()
        .collect()
}

/// The agents whose traffic an expectation is about: the one it was cloned for, the
/// one its scene is bound to, or else every agent that took part in the run. A run that
/// has not bound any agent yet (it starts with expectations) falls back to every agent
/// the proxy has seen.
fn expectation_agents(run: &ActiveRun, task: &AgentTask, traffic: &TrafficBuffer) -> Vec<String> {
    if let Some(id) = &task.required_agent_id {
        return vec![id.clone()];
    }
    if let Some(id) = run.scene_agents.get(&task.binding_key) {
        return vec![id.clone()];
    }
    let mut agents: BTreeSet<String> = run
        .state
        .keys()
        .filter(|k| k.as_str() != "server")
        .cloned()
        .collect();
    agents.extend(run.scene_agents.values().cloned());
    if agents.is_empty() {
        agents.extend(traffic.agents().cloned());
    }
    agents.into_iter().collect()
}

/// Resolves every expectation that the traffic seen so far (or the clock) decides.
/// A resolved expectation can open the next phase, so this repeats until nothing
/// changes. Returns what was resolved.
pub(super) fn evaluate_open_expectations(
    db: &mut Database,
    traffic: &TrafficBuffer,
    now: i64,
) -> Vec<ExpectationResult> {
    let mut resolved_all = Vec::new();
    // Bounded: each pass resolves at least one task or stops.
    for _ in 0..64 {
        let run_ids: Vec<String> = db
            .runs
            .iter()
            .filter(|(_, r)| r.run_state == RunState::Running)
            .map(|(id, _)| id.clone())
            .collect();
        let mut progressed = false;
        for run_id in run_ids {
            let open = match db.runs.get(&run_id) {
                Some(run) => open_server_tasks(run),
                None => continue,
            };
            for task in open {
                let (agents, started, created_at) = {
                    let Some(run) = db.runs.get_mut(&run_id) else {
                        break;
                    };
                    let started = *run.server_task_started.entry(task.id).or_insert(now);
                    (
                        expectation_agents(run, &task, traffic),
                        started,
                        run.created_at,
                    )
                };
                let vars = db.runs.get(&run_id).map(|run| {
                    let mut vars = crate::domains::scenario::variables_for(
                        &run.scenario
                            .scenario
                            .merge_variables_with_lab(run.scenario.lab.as_ref()),
                        task.required_os.as_ref(),
                    );
                    // What earlier tasks saved: `${name}` in a path or script resolves now,
                    // when the phase becomes active, not when the run was built.
                    // With one machine watched, its own values; with several, the run-wide ones.
                    let only = (agents.len() == 1).then(|| agents[0].as_str());
                    for (k, v) in crate::services::run_variables::text_values(run, only) {
                        vars.0.insert(k, v.into());
                    }
                    vars
                });
                let mut task = task;
                if let Some(v) = &vars {
                    task.parameters.replace_with_vars(v);
                }
                let verdict = if !is_expectation(&task.action) {
                    apply_mock_task(db, &run_id, &task)
                } else {
                    match Expectation::from_task(&task) {
                        Ok(exp) => {
                            let exp = match &vars {
                                Some(v) => exp.with_variables(v),
                                None => exp,
                            };
                            // A machine's lane sees only the traffic since its VM was leased, so the
                            // scene before it on the same VM cannot satisfy the expectation.
                            let from = match task.lane {
                                true => crate::services::vm_pool::lease_for(
                                    db,
                                    &run_id,
                                    &task.binding_key,
                                )
                                .map_or(created_at, |l| l.acquired_at.max(created_at)),
                                false => created_at,
                            };
                            let mut exchanges: Vec<&ObservedExchange> =
                                agents.iter().flat_map(|a| traffic.since(a, from)).collect();
                            exchanges.sort_by_key(|e| (e.ts_ms, e.seq));
                            // The run was there a moment ago; a scratch cache covers it going.
                            let mut scratch = CheckCache::default();
                            let cache = match db.runs.get_mut(&run_id) {
                                Some(run) => run.check_caches.entry(task.id).or_default(),
                                None => &mut scratch,
                            };
                            evaluate_cached(&exp, &exchanges, started, now, cache)
                        }
                        Err(e) => Verdict::Fail(Outcome {
                            message: format!("invalid expectation: {e}"),
                            ..Default::default()
                        }),
                    }
                };
                let (ok, outcome) = match verdict {
                    Verdict::Pending => continue,
                    Verdict::Pass(o) => (true, o),
                    Verdict::Fail(o) => (false, o),
                };
                if let Some(run) = db.runs.get_mut(&run_id) {
                    run.expectation_outcomes.insert(task.id, outcome.clone());
                    run.check_caches.remove(&task.id);
                }
                let agent = match is_expectation(&task.action) {
                    true => agents.first().cloned().unwrap_or_else(|| "server".into()),
                    false => "server".into(),
                };
                let result = if ok {
                    Ok(())
                } else {
                    Err(MoxidizeError::Other(outcome.message.clone()))
                };
                resolved_all.push(ExpectationResult {
                    task_id: task.id,
                    action: format!("{:?}", task.action),
                    ok,
                    error: result.as_ref().err().map(|e| e.to_string()),
                });
                ProductionService::record_result(
                    db,
                    AgentTaskResult {
                        outputs: Default::default(),
                        id: task.id,
                        run_id: run_id.clone(),
                        scene_id: task.scene_id,
                        phase_index: task.phase_index,
                        agent,
                        start: started,
                        end: now,
                        limit: task.limit,
                        action: task.action.clone(),
                        parameters: task.parameters.clone(),
                        result,
                    },
                );
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    resolved_all
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use moxidize_core::{
        action::TestActionType,
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
        scenario::TestScenario,
    };
    use serde_json::json;

    use super::*;
    use crate::{
        repository::memory::{Database, MemoryRepository},
        services::ServerServices,
        utils::now_milliseconds,
    };

    const SCENARIO: &str = r#"
name: expectations
description: test
variables: {}
parameters: {}
actions:
  - name: ExpectRegister
    action: HttpResponse
    parameters:
      script: 'status_code == 200 && body.agent == "a1"'
      match_method: POST
      match_path: /api/register
      timeout: 30s
  - name: ExpectHeartbeats
    action: HttpResponse
    parameters:
      script: 'status_code == 200'
      match_path: /api/config
      min_count: 2
      timeout: 30s
  - name: NoServerErrors
    action: HttpResponse
    parameters:
      script: 'status_code < 500'
      mode: all
      timeout: 30s
  - name: Broken
    action: HttpRequest
    parameters:
      mode: sometimes
files: []
scene_preparation: {}
scenes:
  - name: observe
    phases:
      - ExpectRegister
      - ExpectHeartbeats
"#;

    struct Fixture {
        db: Arc<Mutex<Database>>,
        service: ProductionService,
        run_id: String,
    }

    fn fixture(yaml: &str) -> Fixture {
        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(yaml).unwrap();
        let name = scenario.name.clone();
        db.lock().unwrap().scenarios.insert(name.clone(), scenario);
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
        let run_id = service.start_scenario_with_lab(name, None).unwrap();
        Fixture {
            db,
            service,
            run_id,
        }
    }

    fn agent(id: &str) -> ConnectAgent {
        ConnectAgent {
            id: id.into(),
            hostname: id.into(),
            os: Os::Linux,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        }
    }

    fn exchange(
        seq: u64,
        method: &str,
        path: &str,
        status: u16,
        body: serde_json::Value,
    ) -> ObservedExchange {
        ObservedExchange {
            seq,
            ts_ms: now_milliseconds(),
            method: method.into(),
            path: path.into(),
            status,
            response_json: Some(body),
            ..Default::default()
        }
    }

    impl Fixture {
        fn run_state(&self) -> crate::repository::memory::RunState {
            self.db.lock().unwrap().runs[&self.run_id].run_state.clone()
        }
        fn result(&self, task_id: u32) -> Option<AgentTaskResult> {
            let db = self.db.lock().unwrap();
            db.runs[&self.run_id]
                .state
                .values()
                .find_map(|s| s.results.get(&task_id).cloned())
        }
        fn task_id_of(&self, action_name_idx: usize) -> u32 {
            self.db.lock().unwrap().runs[&self.run_id].scenario.tasks[action_name_idx].id
        }
    }

    #[test]
    fn alias_server_actions_keep_their_parameters_and_join_the_phase_queue() {
        let f = fixture(SCENARIO);
        let db = f.db.lock().unwrap();
        let run = &db.runs[&f.run_id];
        assert_eq!(run.scenario.tasks.len(), 2);
        for task in &run.scenario.tasks {
            assert!(
                is_server_action(&task.action),
                "{:?} was left as a Custom alias",
                task.action
            );
            assert!(
                task.parameters.get("script").is_some(),
                "script was not carried over"
            );
        }
        assert_eq!(
            run.pending_queue.len(),
            2,
            "a phase must wait for its expectations"
        );
    }

    #[test]
    fn an_expectation_path_uses_values_saved_earlier_in_the_run() {
        let f = fixture(
            r#"
name: late
description: t
variables: {}
parameters: {}
actions:
  - name: ExpectItem
    action: HttpResponse
    parameters:
      script: 'status_code == 200'
      match_path: /api/items/${item_id}
      timeout: 30s
files: []
scene_preparation: {}
scenes:
  - name: s
    phases: [ExpectItem]
"#,
        );
        f.service.register_new_agent(agent("a1"));
        {
            let mut db = f.db.lock().unwrap();
            let run = db.runs.get_mut(&f.run_id).unwrap();
            crate::services::run_variables::store(
                run,
                [(
                    "item_id".to_string(),
                    moxidize_core::tasks::TaskOutput {
                        value: "42".into(),
                        secret: false,
                    },
                )]
                .into(),
                "a1",
                0,
            );
        }
        let other = f
            .service
            .observe_exchange("a1", exchange(1, "GET", "/api/items/7", 200, json!({})));
        assert!(other.is_empty(), "another item's path must not match");
        let hit = f
            .service
            .observe_exchange("a1", exchange(2, "GET", "/api/items/42", 200, json!({})));
        assert_eq!(hit.len(), 1);
        assert!(hit[0].ok);
    }

    #[test]
    fn a_matching_exchange_resolves_the_expectation_and_the_run_completes() {
        let f = fixture(SCENARIO);
        f.service.register_new_agent(agent("a1"));

        // Unrelated traffic resolves nothing.
        let none = f
            .service
            .observe_exchange("a1", exchange(1, "GET", "/api/online", 200, json!({})));
        assert!(none.is_empty());
        assert_eq!(f.run_state(), RunState::Running);

        let resolved = f.service.observe_exchange(
            "a1",
            exchange(2, "POST", "/api/register", 200, json!({"agent": "a1"})),
        );
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].ok);
        assert_eq!(f.run_state(), RunState::Running, "second phase still open");

        let one = f
            .service
            .observe_exchange("a1", exchange(3, "POST", "/api/config", 200, json!({})));
        assert!(one.is_empty(), "needs two heartbeats");
        let done = f
            .service
            .observe_exchange("a1", exchange(4, "POST", "/api/config", 200, json!({})));
        assert_eq!(done.len(), 1);
        assert!(done[0].ok);

        assert_eq!(f.run_state(), RunState::Completed);
        let db = f.db.lock().unwrap();
        let outcomes = &db.runs[&f.run_id].expectation_outcomes;
        assert_eq!(outcomes[&0].passing_seqs, vec![2]);
        assert_eq!(
            outcomes[&1].passing_seqs,
            vec![3, 4],
            "evidence points at the capture lines"
        );
    }

    #[test]
    fn a_failed_expectation_fails_the_run_and_records_why() {
        let f = fixture(SCENARIO);
        f.service.register_new_agent(agent("a1"));
        // Registered, but as someone else: the script's body.agent check fails.
        f.service.observe_exchange(
            "a1",
            exchange(1, "POST", "/api/register", 200, json!({"agent": "other"})),
        );
        assert_eq!(
            f.run_state(),
            RunState::Running,
            "an expectation is only failed by its deadline"
        );

        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        let later = created + 31_000;
        let resolved = {
            let mut db = f.db.lock().unwrap();
            let traffic = f.service.traffic.lock().unwrap();
            evaluate_open_expectations(&mut db, &traffic, later)
        };
        assert_eq!(resolved.len(), 1);
        assert!(!resolved[0].ok);
        assert!(resolved[0]
            .error
            .as_deref()
            .unwrap()
            .contains("timed out after 30s"));
        let result = f.result(f.task_id_of(0)).expect("a result is recorded");
        assert!(result.result.is_err());
        let db = f.db.lock().unwrap();
        assert_eq!(
            db.runs[&f.run_id].expectation_outcomes[&0].failing_seqs,
            vec![1]
        );
    }

    #[test]
    fn nothing_is_decided_before_the_deadline_without_traffic() {
        let f = fixture(SCENARIOS_WITH_DEADLINE_CHECK);
        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        let mut db = f.db.lock().unwrap();
        let traffic = f.service.traffic.lock().unwrap();
        assert!(evaluate_open_expectations(&mut db, &traffic, created + 1_000).is_empty());
        assert_eq!(
            evaluate_open_expectations(&mut db, &traffic, created + 61_000).len(),
            1
        );
    }

    const SCENARIOS_WITH_DEADLINE_CHECK: &str = r#"
name: deadline
description: test
variables: {}
parameters: {}
actions:
  - name: Wait60
    action: HttpResponse
    parameters:
      script: 'true'
      timeout: 60s
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Wait60
"#;

    #[test]
    fn agent_work_in_a_later_phase_waits_for_the_expectation() {
        let yaml = SCENARIO.replace(
            "      - ExpectHeartbeats
",
            "      - ExpectHeartbeats
      - Wait
",
        );
        let f = fixture(&yaml);
        f.service.register_new_agent(agent("a1"));
        assert!(
            f.service.get_next_task_for_agent("a1").is_none(),
            "the active phase is an expectation, nothing for an agent to run yet"
        );
        f.service.observe_exchange(
            "a1",
            exchange(1, "POST", "/api/register", 200, json!({"agent": "a1"})),
        );
        assert!(
            f.service.get_next_task_for_agent("a1").is_none(),
            "heartbeats still pending"
        );
        f.service
            .observe_exchange("a1", exchange(2, "POST", "/api/config", 200, json!({})));
        f.service
            .observe_exchange("a1", exchange(3, "POST", "/api/config", 200, json!({})));
        let next = f
            .service
            .get_next_task_for_agent("a1")
            .expect("the Wait phase is now active");
        assert_eq!(next.action, TestActionType::Wait);
    }

    #[test]
    fn traffic_from_before_the_run_does_not_count() {
        let f = fixture(SCENARIO);
        f.service.register_new_agent(agent("a1"));
        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        let mut old = exchange(1, "POST", "/api/register", 200, json!({"agent": "a1"}));
        old.ts_ms = created - 60_000;
        // The sender's clock cannot be trusted past the run's start; this stands in for
        // an exchange that really happened earlier.
        {
            let mut traffic = f.service.traffic.lock().unwrap();
            traffic.push("a1", old);
        }
        let mut db = f.db.lock().unwrap();
        let traffic = f.service.traffic.lock().unwrap();
        assert!(evaluate_open_expectations(&mut db, &traffic, created + 1).is_empty());
    }

    const ALL_MODE: &str = r#"
name: allmode
description: test
variables: {}
parameters: {}
actions:
  - name: NoServerErrors
    action: HttpResponse
    parameters:
      script: 'status_code < 500'
      mode: all
      timeout: 30s
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - NoServerErrors
"#;

    #[test]
    fn all_mode_fails_the_run_on_the_first_bad_exchange() {
        let f = fixture(ALL_MODE);
        f.service.register_new_agent(agent("a1"));
        assert!(f
            .service
            .observe_exchange("a1", exchange(1, "GET", "/a", 200, json!({})))
            .is_empty());
        let resolved = f
            .service
            .observe_exchange("a1", exchange(2, "GET", "/b", 502, json!({})));
        assert_eq!(resolved.len(), 1);
        assert!(!resolved[0].ok);
        assert_eq!(f.run_state(), RunState::Failed);
        let db = f.db.lock().unwrap();
        assert_eq!(
            db.runs[&f.run_id].expectation_outcomes[&0].failing_seqs,
            vec![2]
        );
    }

    #[test]
    fn all_mode_passes_when_the_window_closes_cleanly() {
        let f = fixture(ALL_MODE);
        f.service.register_new_agent(agent("a1"));
        f.service
            .observe_exchange("a1", exchange(1, "GET", "/a", 200, json!({})));
        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        let resolved = {
            let mut db = f.db.lock().unwrap();
            let traffic = f.service.traffic.lock().unwrap();
            evaluate_open_expectations(&mut db, &traffic, created + 31_000)
        };
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].ok, "{:?}", resolved[0].error);
        assert_eq!(f.run_state(), RunState::Completed);
    }

    #[test]
    fn a_misconfigured_expectation_fails_with_a_clear_message_instead_of_hanging() {
        let yaml = SCENARIO.replace(
            "      - ExpectRegister
      - ExpectHeartbeats
",
            "      - Broken
",
        );
        let f = fixture(&yaml);
        f.service.register_new_agent(agent("a1"));
        let resolved = f
            .service
            .observe_exchange("a1", exchange(1, "GET", "/a", 200, json!({})));
        assert_eq!(resolved.len(), 1);
        assert!(!resolved[0].ok);
        assert!(
            resolved[0]
                .error
                .as_deref()
                .unwrap()
                .contains("invalid expectation"),
            "{:?}",
            resolved[0].error
        );
    }

    #[test]
    fn observing_traffic_never_reserves_or_dispatches_agent_work() {
        let f = fixture(SCENARIO);
        f.service.register_new_agent(agent("a1"));
        f.service
            .observe_exchange("a1", exchange(1, "GET", "/x", 200, json!({})));
        let db = f.db.lock().unwrap();
        assert!(db.runs[&f.run_id].reserved_tasks.is_empty());
    }

    #[test]
    fn a_completed_run_is_not_evaluated_again() {
        let f = fixture(ALL_MODE);
        f.service.register_new_agent(agent("a1"));
        f.service
            .observe_exchange("a1", exchange(1, "GET", "/a", 502, json!({})));
        assert_eq!(f.run_state(), RunState::Failed);
        let again = f
            .service
            .observe_exchange("a1", exchange(2, "GET", "/b", 502, json!({})));
        assert!(again.is_empty());
    }
}
