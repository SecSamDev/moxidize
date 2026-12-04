//! Values a task saves (`HttpCall` `capture`) reach the tasks that follow, and never reach
//! the archived `run.json`.
use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    scenario::TestScenario,
    tasks::{AgentTask, AgentTaskResult, TaskOutput},
};

const SCENARIO: &str = r#"
name: flow
description: t
variables:
  api_host: "backend"
parameters: {}
actions:
  - name: Login
    action: HttpCall
    parameters:
      url: "https://${api_host}/token"
      capture: { api_token: /access_token, item_id: /id }
      secret: [api_token]
files: []
scene_preparation: {}
scenes:
  - name: s
    phases: [Login, Wait]
"#;

fn agent() -> ConnectAgent {
    ConnectAgent {
        id: "a1".into(),
        hostname: "host-a1".into(),
        os: Os::Linux,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    }
}

fn service_with(yaml: &str) -> (ProductionService, Arc<Mutex<Database>>) {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(yaml).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(agent());
    (service, db)
}

fn finished(task: &AgentTask, outputs: &[(&str, &str, bool)]) -> AgentTaskResult {
    let mut r = AgentTaskResult::from(task.clone());
    r.end = 1;
    r.outputs = outputs
        .iter()
        .map(|(k, v, s)| {
            (
                k.to_string(),
                TaskOutput {
                    value: v.to_string(),
                    secret: *s,
                },
            )
        })
        .collect();
    r
}

#[test]
fn a_saved_value_reaches_the_next_task_and_stays_out_of_run_json() {
    let (service, db) = service_with(SCENARIO);
    service
        .start_scenario_with_lab("flow".into(), None)
        .unwrap();

    let first = service.get_next_task_for_agent("a1").expect("login task");
    let ctx = first.scenario_context.as_ref().unwrap();
    assert!(
        !ctx.variables.global.0.contains_key("api_token"),
        "nothing saved yet"
    );
    service.set_task_as_executed(finished(
        &first,
        &[
            ("api_token", "tok-abcdef-123456", true),
            ("item_id", "42", false),
        ],
    ));

    let second = service.get_next_task_for_agent("a1").expect("next task");
    let vars = &second.scenario_context.as_ref().unwrap().variables.global;
    assert_eq!(
        String::try_from(vars.0.get("api_token").unwrap()).unwrap(),
        "tok-abcdef-123456"
    );
    assert_eq!(
        String::try_from(vars.0.get("item_id").unwrap()).unwrap(),
        "42"
    );

    let db = db.lock().unwrap();
    let run = db.runs.values().next().unwrap();
    // The stored result carries no values: they live in one place only.
    assert!(run.state["a1"].results[&first.id].outputs.is_empty());
    let json = String::from_utf8(archive::redacted_run_json(run)).unwrap();
    assert!(
        !json.contains("tok-abcdef-123456"),
        "secret leaked into run.json"
    );
    assert!(json.contains("42"), "plain values stay readable");
    assert!(archive::run_secrets(run).contains(&"tok-abcdef-123456".to_string()));
}

#[test]
fn a_result_from_an_agent_the_task_was_not_reserved_for_saves_nothing() {
    let (service, db) = service_with(SCENARIO);
    service
        .start_scenario_with_lab("flow".into(), None)
        .unwrap();
    let first = service.get_next_task_for_agent("a1").unwrap();
    let mut forged = finished(&first, &[("item_id", "evil", false)]);
    forged.agent = "someone-else".into();
    service.set_task_as_executed(forged);
    let db = db.lock().unwrap();
    assert!(db.runs.values().next().unwrap().variables.is_empty());
}

#[test]
fn a_saved_name_that_a_variable_already_defines_is_refused_at_start() {
    let yaml = SCENARIO.replace(
        "variables:\n  api_host: \"backend\"",
        "variables:\n  api_host: \"backend\"\n  item_id: \"preset\"",
    );
    let (service, _db) = service_with(&yaml);
    let err = service
        .start_scenario_with_lab("flow".into(), None)
        .expect_err("must be refused");
    assert!(err.to_string().contains("item_id"), "{err}");
}

#[test]
fn values_from_a_failed_task_are_kept_so_cleanup_can_use_them() {
    let (service, db) = service_with(SCENARIO);
    service
        .start_scenario_with_lab("flow".into(), None)
        .unwrap();
    let first = service.get_next_task_for_agent("a1").unwrap();
    let mut failed = finished(&first, &[("item_id", "9", false)]);
    failed.result = Err(moxidize_core::err::MoxidizeError::Other(
        "assert failed".into(),
    ));
    service.set_task_as_executed(failed);
    let db = db.lock().unwrap();
    assert_eq!(
        db.runs.values().next().unwrap().variables["item_id"].value,
        "9"
    );
}

#[test]
fn each_machine_sees_its_own_saved_values() {
    let yaml = SCENARIO
        .replace(
            "scene_preparation: {}",
            "scene_preparation: {}\nmachine_profiles:\n  pool:\n    strategy: broadcast\n    environments:\n      - hostname: host-a1\n        variables: {}\n      - hostname: host-a2\n        variables: {}",
        )
        .replace("  - name: s\n", "  - name: s\n    execution:\n      targets: pool\n");
    let (service, db) = service_with(&yaml);
    let mut other = agent();
    other.id = "a2".into();
    other.hostname = "host-a2".into();
    service.register_new_agent(other);
    service
        .start_scenario_with_lab("flow".into(), None)
        .unwrap();

    let t1 = service.get_next_task_for_agent("a1").expect("a1 login");
    let t2 = service.get_next_task_for_agent("a2").expect("a2 login");
    service.set_task_as_executed(finished(&t1, &[("item_id", "from-a1", false)]));
    service.set_task_as_executed(finished(&t2, &[("item_id", "from-a2", false)]));

    let next = |id: &str| {
        let task = service.get_next_task_for_agent(id).expect("next task");
        let vars = task.scenario_context.unwrap().variables.global;
        String::try_from(vars.0.get("item_id").unwrap()).unwrap()
    };
    assert_eq!(next("a1"), "from-a1");
    assert_eq!(next("a2"), "from-a2");
    let db = db.lock().unwrap();
    let run = db.runs.values().next().unwrap();
    assert!(crate::services::run_variables::text_values(run, None).contains_key("item_id"));
}
