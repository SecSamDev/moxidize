use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    scenario::TestScenario,
};

const SCENARIO: &str = r#"
name: needs-files
description: t
variables: {}
parameters:
  windows:
    $installer: MyApp.msi
  linux:
    $installer: myapp.deb
actions: []
files: [MyApp.msi, myapp.deb]
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;

#[test]
fn a_run_is_refused_until_its_installer_is_uploaded() {
    let dir = std::env::temp_dir().join(format!(
        "mox-files-{}-{}",
        std::process::id(),
        crate::utils::generate_trace_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let db = Arc::new(Mutex::new(Database::default()));
    let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
    db.lock()
        .unwrap()
        .scenarios
        .insert(scenario.name.clone(), scenario);
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios))
        .with_workspace_dir(dir.clone());
    service.register_new_agent(ConnectAgent {
        id: "w1".into(),
        hostname: "w1".into(),
        os: Os::Windows,
        arch: Arch::X64,
        ip: "127.0.0.1".into(),
        os_version: String::new(),
        tags: vec![],
        role: AgentRole::RunExecutor,
        capabilities: AgentCapabilities::default(),
    });

    let err = service
        .start_scenario_with_lab("needs-files".into(), None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("MyApp.msi") && err.contains("upload"), "{err}");
    assert!(
        !err.contains("myapp.deb"),
        "no Linux agent is connected: {err}"
    );
    assert!(db.lock().unwrap().runs.is_empty());

    std::fs::write(dir.join("MyApp.msi"), b"x").unwrap();
    assert!(service
        .start_scenario_with_lab("needs-files".into(), None)
        .is_ok());
}
