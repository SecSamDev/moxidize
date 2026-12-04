//! One scene on several machines: each machine's copy of a task gets the variables of the
//! environment that machine matched.
use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    scenario::TestScenario,
};

const SCENARIO: &str = r#"
name: flavors
description: t
variables:
  installer: ""
parameters: {}
actions: []
files: []
scene_preparation: {}
machine_profiles:
  pool:
    strategy: broadcast
    environments:
      - hostname: host-a1
        variables:
          installer: "app-el8.rpm"
      - hostname: host-a2
        variables:
          installer: "app-bookworm.deb"
scenes:
  - name: s
    execution:
      targets: pool
    phases: [Wait]
"#;

fn agent(id: &str) -> ConnectAgent {
    ConnectAgent {
        id: id.into(),
        hostname: format!("host-{id}"),
        os: Os::Linux,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    }
}

fn installer_of(task: &moxidize_core::tasks::AgentTask) -> Option<String> {
    let ctx = task.scenario_context.as_ref()?;
    ctx.variables
        .global
        .get("installer")
        .and_then(|p| String::try_from(p).ok())
}

#[test]
fn each_machine_is_dispatched_its_own_variables() {
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
    service.register_new_agent(agent("a1"));
    service.register_new_agent(agent("a2"));
    service
        .start_scenario_with_lab("flavors".into(), None)
        .unwrap();

    let t1 = service.get_next_task_for_agent("a1").expect("a1 has work");
    let t2 = service.get_next_task_for_agent("a2").expect("a2 has work");
    assert_eq!(installer_of(&t1).as_deref(), Some("app-el8.rpm"));
    assert_eq!(installer_of(&t2).as_deref(), Some("app-bookworm.deb"));
    assert_eq!(t1.machine_variables["installer"], "app-el8.rpm");
}
