use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    scenario::TestScenario,
    tasks::AgentTaskResult,
};

const SCENARIO: &str = r#"
name: two-steps
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Wait
      - Wait
"#;

fn setup() -> (ProductionService, Arc<Mutex<Database>>) {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(ConnectAgent {
        id: "a1".into(),
        hostname: "host-a1".into(),
        os: Os::Linux,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });
    (service, db)
}

fn complete(service: &ProductionService, task: moxidize_core::tasks::AgentTask) {
    let mut result = AgentTaskResult::from(task);
    result.agent = "a1".into();
    service.set_task_as_executed(result);
}

fn scripted_run(db: &Arc<Mutex<Database>>, run_id: &str, script: &str) {
    let mut guard = db.lock().unwrap();
    let mut run = crate::repository::memory::ActiveRun {
        run_id: run_id.into(),
        run_state: RunState::Running,
        ..Default::default()
    };
    run.scenario.attribution_script = Some(script.into());
    guard.runs.insert(run_id.into(), run);
    guard
        .agent_runs
        .entry("a1".into())
        .or_default()
        .insert(run_id.into());
}

fn some_request() -> mock::MockRequest {
    mock::MockRequest {
        method: "GET".into(),
        path: "/api/x".into(),
        query: None,
        headers: Default::default(),
        json: None,
    }
}

#[test]
fn should_not_hold_db_lock_while_evaluating_attribution_scripts() {
    let (service, db) = setup();
    scripted_run(&db, "r1", "#{agent: \"a1\", session: \"s\"}");
    let lock_was_free = std::cell::Cell::new(None);
    let outcome = service.attribute_with("127.0.0.1", &some_request(), |_, _, _| {
        lock_was_free.set(Some(db.try_lock().is_ok()));
        Ok(Some(attribution::Claim {
            agent: Some("a1".into()),
            session: Some("s".into()),
        }))
    });
    assert_eq!(
        lock_was_free.get(),
        Some(true),
        "the database lock was held while a script ran"
    );
    match outcome {
        Attribution::Claimed { agent, run_id, .. } => {
            assert_eq!((agent.id.as_str(), run_id.as_str()), ("a1", "r1"));
        }
        _ => panic!("expected a claim"),
    }
    // The session was remembered once the lock was taken again.
    let remembered = &db.lock().unwrap().runs["r1"].sessions;
    assert_eq!(
        remembered
            .get(&attribution::session_key("s"))
            .map(String::as_str),
        Some("a1")
    );
}

#[test]
fn should_read_mock_files_without_holding_the_db_lock() {
    let (service, db) = setup();
    scripted_run(&db, "r1", "()");
    {
        let mut guard = db.lock().unwrap();
        let run = guard.runs.get_mut("r1").unwrap();
        run.scenario.mock_mode = mock::MockMode::Stub;
        run.mocks.install(mock::MockRule {
            name: "from-file".into(),
            status: 200,
            body_file: Some("reply.json".into()),
            ..Default::default()
        });
    }
    let lock_was_free = std::cell::Cell::new(None);
    let decision = service.mock_decision_with("a1", Some("r1"), &some_request(), |name| {
        assert_eq!(name, "reply.json");
        lock_was_free.set(Some(db.try_lock().is_ok()));
        Some(Arc::new(b"{\"from\":\"file\"}".to_vec()))
    });
    assert_eq!(
        lock_was_free.get(),
        Some(true),
        "the database lock was held while a mock file was read"
    );
    match decision {
        Some((_, mock::MockDecision::Reply(reply))) => {
            assert_eq!(reply.body, b"{\"from\":\"file\"}");
            assert_eq!(reply.hit, 1);
        }
        other => panic!("expected a reply, got {other:?}"),
    }
}

#[test]
fn a_mock_file_missing_from_the_store_fails_the_rule_not_the_proxy() {
    let (service, db) = setup();
    scripted_run(&db, "r1", "()");
    {
        let mut guard = db.lock().unwrap();
        let run = guard.runs.get_mut("r1").unwrap();
        run.scenario.mock_mode = mock::MockMode::Stub;
        run.mocks.install(mock::MockRule {
            name: "gone".into(),
            status: 200,
            body_file: Some("missing.bin".into()),
            ..Default::default()
        });
    }
    let decision = service.mock_decision_with("a1", Some("r1"), &some_request(), |_| None);
    assert!(matches!(
        decision,
        Some((_, mock::MockDecision::Failed { .. }))
    ));
}

#[test]
fn a_script_that_names_an_agent_the_run_does_not_have_claims_nothing() {
    let (service, db) = setup();
    scripted_run(&db, "r1", "#{agent: \"ghost\"}");
    let outcome = service.attribute_with("127.0.0.1", &some_request(), |_, _, _| {
        Ok(Some(attribution::Claim {
            agent: Some("ghost".into()),
            session: None,
        }))
    });
    assert!(matches!(outcome, Attribution::Unclaimed));
}

#[test]
fn two_runs_claiming_one_request_is_ambiguous() {
    let (service, db) = setup();
    scripted_run(&db, "r1", "x");
    scripted_run(&db, "r2", "x");
    let outcome = service.attribute_with("127.0.0.1", &some_request(), |_, _, _| {
        Ok(Some(attribution::Claim {
            agent: Some("a1".into()),
            session: None,
        }))
    });
    assert!(matches!(outcome, Attribution::Ambiguous(runs) if runs.len() == 2));
}

#[test]
fn agent_is_queued_for_cleanup_once_the_run_completes() {
    let (service, _db) = setup();
    service
        .start_scenario_with_lab("two-steps".into(), None)
        .unwrap();
    let first = service.get_next_task_for_agent("a1").unwrap();
    complete(&service, first);
    assert!(
        !service.take_run_cleanup("a1"),
        "the run is still in progress"
    );
    let second = service.get_next_task_for_agent("a1").unwrap();
    complete(&service, second);
    assert!(service.get_next_task_for_agent("a1").is_none());
    assert!(service.take_run_cleanup("a1"), "run ended: CleanTask due");
    assert!(!service.take_run_cleanup("a1"), "only once");
}

#[test]
fn agent_is_queued_for_cleanup_when_the_run_is_stopped() {
    let (service, _db) = setup();
    let run_id = service
        .start_scenario_with_lab("two-steps".into(), None)
        .unwrap();
    service.get_next_task_for_agent("a1").unwrap();
    service.stop_run(&run_id).unwrap();
    assert!(service.take_run_cleanup("a1"));
    assert!(!service.take_run_cleanup("a1"));
}

#[test]
fn server_is_never_queued_and_dispatch_clears_the_entry() {
    let (service, db) = setup();
    let run_id = service
        .start_scenario_with_lab("two-steps".into(), None)
        .unwrap();
    let first = service.get_next_task_for_agent("a1").unwrap();
    complete(&service, first);
    {
        let mut db = db.lock().unwrap();
        db.runs
            .get_mut(&run_id)
            .unwrap()
            .state
            .insert("server".into(), Default::default());
        db.queue_run_cleanup(&run_id);
        assert!(!db.pending_run_cleanup.contains("server"));
        assert!(db.pending_run_cleanup.contains("a1"));
    }
    // A new task for the agent supersedes the pending notice.
    service
        .get_next_task_for_agent("a1")
        .expect("the second phase is dispatched");
    assert!(!service.take_run_cleanup("a1"));
}
