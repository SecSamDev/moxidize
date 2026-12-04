use super::super::*;
use crate::repository::memory::{Database, MemoryRepository, RunState};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    err::MoxidizeError,
    scenario::TestScenario,
    tasks::AgentTaskResult,
};

const SCENARIO: &str = r#"
name: cleans-up
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation:
  cleanup:
    actions:
      - CleanTmpFolder
scenes:
  - name: s
    phases:
      - Wait
"#;

/// Runs the scenario to the end on one agent; `fail` says which task ids fail.
fn run_to_end(fail: impl Fn(&moxidize_core::tasks::AgentTask) -> bool) -> (Database, String) {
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
    let run_id = service
        .start_scenario_with_lab("cleans-up".into(), None)
        .unwrap();
    let mut guard = 0;
    while let Some(task) = service.get_next_task_for_agent("a1") {
        let mut result = AgentTaskResult::from(task.clone());
        result.agent = "a1".into();
        result.result = if fail(&task) {
            Err(MoxidizeError::Other("nothing to clean".into()))
        } else {
            Ok(())
        };
        service.set_task_as_executed(result);
        guard += 1;
        assert!(guard < 20, "the run never ended");
    }
    let snapshot = db.lock().unwrap().clone();
    (snapshot, run_id)
}

#[test]
fn a_failing_cleanup_task_does_not_fail_the_scene_or_the_run() {
    let (db, run_id) = run_to_end(|t| t.ignore_failure);
    let run = &db.runs[&run_id];
    assert!(
        run.scenario.tasks.iter().any(|t| t.ignore_failure),
        "cleanup tasks are marked"
    );
    assert_eq!(run.run_state, RunState::Completed);
    let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
    assert_eq!(report.data.status, "pass");
    let statuses: Vec<&str> = report.data.scenes[0]
        .tasks
        .iter()
        .flat_map(|t| t.results.iter().map(|r| r.status.as_str()))
        .collect();
    assert!(statuses.contains(&"ignored"), "{statuses:?}");
    assert!(!statuses.contains(&"fail"), "{statuses:?}");
    assert!(report.report.contains("⚠️"), "{}", report.report);
    let junit = crate::services::production::archive::junit_xml(&report.data, 1000);
    assert!(junit.contains("failures=\"0\""), "{junit}");
    assert!(junit.contains("cleanup failed (ignored)"), "{junit}");
}

#[test]
fn a_failing_scene_task_still_fails_the_run() {
    let (db, run_id) = run_to_end(|t| !t.ignore_failure);
    assert_eq!(db.runs[&run_id].run_state, RunState::Failed);
    let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
    assert_eq!(report.data.status, "fail");
}

/// The task listing must agree with the report about a cleanup that failed.
#[test]
fn should_list_an_ignored_cleanup_failure_as_the_report_does() {
    let (db, run_id) = run_to_end(|t| t.ignore_failure);
    let db = Arc::new(Mutex::new(db));
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    let listing = service.get_run_tasks(&run_id).unwrap();

    let cleanup: Vec<_> = listing
        .tasks
        .iter()
        .filter(|t| {
            db.lock().unwrap().runs[&run_id]
                .scenario
                .tasks
                .iter()
                .any(|s| s.id == t.id && s.ignore_failure)
        })
        .collect();
    assert!(!cleanup.is_empty());
    for task in cleanup {
        assert_eq!(task.results[0].status, "ignored", "{task:?}");
        assert_eq!(
            task.state, "pass",
            "an ignored failure must not fail the task"
        );
    }
    assert!(
        listing.tasks.iter().all(|t| t.state != "fail"),
        "{:?}",
        listing.tasks
    );
}
