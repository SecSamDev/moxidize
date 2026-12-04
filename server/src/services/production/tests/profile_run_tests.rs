use super::super::*;
use crate::repository::memory::{Database, MemoryRepository};
use moxidize_core::{
    api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
    parameters::TestParameter,
    scenario::TestScenario,
};

const SCENARIO: &str = r#"
name: versioned
description: t
variables:
  windows:
    version: "0.0.1"
parameters:
  windows:
    $installer: "myapp-${version}.msi"
files: ["myapp-${version}.msi"]
required_variables: [version]
default_profiles: [env]
actions: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
laboratories:
  - id: lab
    variables:
      version: "lab-version"
"#;

const NEEDS_VERSION: &str = r#"
name: needs
description: t
variables: {}
parameters:
  $installer: "myapp-${version}.msi"
required_variables: [version]
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;

const EXPECTS_VERSION: &str = r#"
name: expects
description: t
variables:
  version: "0.0.1"
parameters: {}
actions:
  - name: ExpectVersion
    action: HttpResponse
    parameters:
      script: 'body.v == "${version}" && vars.version == "${version}" && "${nope}" == "${" + "nope}"'
      timeout: 30s
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - ExpectVersion
"#;

struct Fx {
    service: ProductionService,
    db: Arc<Mutex<Database>>,
    files: std::path::PathBuf,
}

fn fixture(tag: &str) -> Fx {
    let root = std::env::temp_dir().join(format!(
        "mox-profrun-{tag}-{}-{}",
        std::process::id(),
        crate::utils::generate_trace_id()
    ));
    let files = root.join("files");
    let profiles = root.join("profiles");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("env.yaml"),
        "variables:\n  server: s1\n  api_key: abc123\n",
    )
    .unwrap();
    std::fs::write(
        profiles.join("rel-2.yaml"),
        "variables:\n  version: \"2.0.0\"\n",
    )
    .unwrap();
    let db = Arc::new(Mutex::new(Database::default()));
    for yaml in [SCENARIO, NEEDS_VERSION, EXPECTS_VERSION] {
        let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
        db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    }
    let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
    let service = ProductionService::new(MemoryRepository::new(&db, &scenarios))
        .with_workspace_dir(root.clone());
    service.load_profiles_from(&profiles);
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
    Fx { service, db, files }
}

fn windows_version(f: &Fx, run: &str) -> String {
    let db = f.db.lock().unwrap();
    let r = &db.runs[run];
    let merged = r
        .scenario
        .scenario
        .merge_variables_with_lab(r.scenario.lab.as_ref());
    match merged.windows.0.get("version") {
        Some(TestParameter::Text(t)) => t.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_profile_beats_the_template_even_in_the_os_bucket_and_the_lab() {
    let f = fixture("beats");
    std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
    let run = f
        .service
        .start_scenario_with_profiles("versioned".into(), Some("lab".into()), vec!["rel-2".into()])
        .unwrap();
    assert_eq!(windows_version(&f, &run), "2.0.0");
    let db = f.db.lock().unwrap();
    // The scenario's own default profile came first, then the one the run named.
    assert_eq!(db.runs[&run].profiles, vec!["env", "rel-2"]);
    assert_eq!(
        db.runs[&run]
            .profile_values
            .get("version")
            .map(String::as_str),
        Some("2.0.0")
    );
    assert_eq!(
        db.runs[&run]
            .profile_values
            .get("server")
            .map(String::as_str),
        Some("s1")
    );
}

#[test]
fn a_profile_value_reaches_the_server_evaluated_expectation() {
    use crate::services::expectations::ObservedExchange;
    for (profiles, version) in [(vec![], "0.0.1"), (vec!["rel-2".to_string()], "2.0.0")] {
        let f = fixture("expect");
        let run = f
            .service
            .start_scenario_with_profiles("expects".into(), None, profiles)
            .unwrap();
        {
            let db = f.db.lock().unwrap();
            let task = &db.runs[&run].scenario.tasks[0];
            let script: String = task.parameters.get("script").unwrap().try_into().unwrap();
            assert!(
                script.contains(&format!("body.v == \"{version}\"")),
                "{script}"
            );
            // A name that is not a variable stays literal.
            assert!(script.contains("\"${nope}\""), "{script}");
        }
        let mut db = f.db.lock().unwrap();
        let created = db.runs[&run].created_at;
        let mut traffic = super::super::traffic::TrafficBuffer::default();
        traffic.push(
            "w1",
            ObservedExchange {
                seq: 1,
                ts_ms: created + 1,
                method: "GET".into(),
                path: "/x".into(),
                status: 200,
                response_json: Some(serde_json::json!({ "v": version })),
                ..Default::default()
            },
        );
        let done =
            super::super::server_tasks::evaluate_open_expectations(&mut db, &traffic, created + 2);
        assert_eq!(done.len(), 1);
        assert!(done[0].ok, "{:?}", done[0].error);
    }
}

#[test]
fn credential_like_values_are_masked_in_the_record_and_in_the_listing() {
    let f = fixture("mask");
    std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
    let run = f
        .service
        .start_scenario_with_profiles("versioned".into(), None, vec!["rel-2".into()])
        .unwrap();
    assert_eq!(
        f.db.lock().unwrap().runs[&run].profile_values["api_key"],
        "***"
    );
    let listed = f.service.list_profiles();
    let env = listed.iter().find(|p| p.name == "env").unwrap();
    assert_eq!(env.variables["api_key"], "***");
    assert_eq!(env.variables["server"], "s1");
}

#[test]
fn explicit_overrides_beat_profiles_and_the_os_bucket() {
    let f = fixture("override");
    std::fs::write(f.files.join("myapp-9.9.9.msi"), b"x").unwrap();
    let run = f
        .service
        .start_run(
            "versioned".into(),
            None,
            RunOptions {
                profiles: vec!["rel-2".into()],
                variable_overrides: [("version".to_string(), "9.9.9".to_string())].into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(windows_version(&f, &run), "9.9.9");
    assert_eq!(
        f.db.lock().unwrap().runs[&run].profile_values["version"],
        "9.9.9"
    );
}

#[test]
fn the_file_check_sees_through_the_version_variable() {
    let f = fixture("preflight");
    let err = f
        .service
        .start_scenario_with_profiles("versioned".into(), None, vec!["rel-2".into()])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("myapp-2.0.0.msi") && err.contains("upload"),
        "{err}"
    );
    assert!(f.db.lock().unwrap().runs.is_empty());
}

#[test]
fn a_missing_required_variable_names_it_and_the_profiles_that_exist() {
    let f = fixture("required");
    let err = f
        .service
        .start_scenario_with_lab("needs".into(), None)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("version") && err.contains("--profile"),
        "{err}"
    );
    assert!(err.contains("env, rel-2"), "{err}");
    std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
    let started =
        f.service
            .start_scenario_with_profiles("needs".into(), None, vec!["rel-2".into()]);
    assert!(started.is_ok(), "{started:?}");
}

#[test]
fn a_quick_run_refused_at_start_names_the_scenario_not_its_transient_copy() {
    let f = fixture("quickname");
    let err = f
        .service
        .quick_run(moxidize_core::api::user_actions::QuickRunConfig {
            inline_scenario: Some(NEEDS_VERSION.to_string()),
            ..Default::default()
        })
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Scenario 'needs'") && !err.contains("quickrun"),
        "{err}"
    );
}

#[test]
fn an_action_the_scenario_does_not_define_refuses_the_run() {
    let f = fixture("undefined");
    let yaml = NEEDS_VERSION.replace("name: needs", "name: typo").replace(
        "      - Install\n",
        "      - Install\n      - NoSuchAction\n",
    );
    let s: TestScenario = serde_yaml::from_str(&yaml).unwrap();
    f.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    let err = f
        .service
        .start_scenario_with_profiles("typo".into(), None, vec!["rel-2".into()])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("NoSuchAction") && err.contains("does not define"),
        "{err}"
    );
    assert!(f.db.lock().unwrap().runs.is_empty());
}

#[test]
fn an_unknown_profile_is_refused_with_the_available_ones() {
    let f = fixture("unknown");
    let err = f
        .service
        .start_scenario_with_profiles("versioned".into(), None, vec!["nope".into()])
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("unknown profile 'nope'") && err.contains("rel-2"),
        "{err}"
    );
}

#[test]
fn a_trigger_applies_its_profiles_and_the_detected_version_wins() {
    let f = fixture("trigger");
    let yaml = r#"
name: triggered
description: t
variables: {}
parameters:
  $installer: "myapp-${trigger_version}.msi"
required_variables: [server]
default_profiles: [env]
triggers:
  - software: myapp
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;
    let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
    f.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
    {
        let mut db = f.db.lock().unwrap();
        db.pending_trigger_runs
            .push(crate::repository::memory::QueuedTriggeredRun {
                scenario: "triggered".into(),
                software: "myapp".into(),
                version: "3.1.4".into(),
                environment: "default".into(),
                ..Default::default()
            });
        let set = f.service.profiles.read().unwrap();
        triggers::maybe_activate_next_triggered_scenario(&mut db, None, &set, None);
    }
    let db = f.db.lock().unwrap();
    let run = db.runs.values().next().expect("the trigger started a run");
    assert_eq!(run.profiles, vec!["env"]);
    assert_eq!(run.profile_values["server"], "s1");
    assert_eq!(run.profile_values["trigger_version"], "3.1.4");
}

const TRIGGERED: &str = r#"
name: triggered
description: t
variables: {}
parameters: {}
required_variables: [server]
default_profiles: [env]
triggers:
  - software: myapp
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;

fn queued(scenario: &str) -> crate::repository::memory::QueuedTriggeredRun {
    crate::repository::memory::QueuedTriggeredRun {
        scenario: scenario.into(),
        software: "myapp".into(),
        version: "3.1.4".into(),
        environment: "default".into(),
        ..Default::default()
    }
}

/// Queues `runs` behind the `triggered` scenario and activates `calls` times.
fn activate(f: &Fx, runs: Vec<crate::repository::memory::QueuedTriggeredRun>, calls: usize) {
    let s: TestScenario = serde_yaml::from_str(TRIGGERED).unwrap();
    let mut db = f.db.lock().unwrap();
    db.scenarios.insert(s.name.clone(), s);
    db.pending_trigger_runs.extend(runs);
    let set = f.service.profiles.read().unwrap();
    for _ in 0..calls {
        triggers::maybe_activate_next_triggered_scenario(&mut db, None, &set, None);
    }
}

#[test]
fn a_trigger_for_a_missing_scenario_does_not_block_the_ones_behind_it() {
    let f = fixture("trigger-missing");

    activate(&f, vec![queued("gone"), queued("triggered")], 2);

    let db = f.db.lock().unwrap();
    assert_eq!(
        db.runs.len(),
        1,
        "the trigger behind the missing one starts"
    );
    assert!(
        db.pending_trigger_runs.iter().any(|r| r.scenario == "gone"),
        "the missing one stays queued in case the scenario comes back"
    );
}

#[test]
fn a_trigger_run_never_replaces_a_live_run_with_the_same_id() {
    let f = fixture("trigger-collision");
    f.db.lock().unwrap().runs.insert(
        "fixed".into(),
        crate::repository::memory::ActiveRun {
            run_id: "fixed".into(),
            trace_id: "original".into(),
            ..Default::default()
        },
    );
    let mut run = queued("triggered");
    run.run_id = "fixed".into();

    activate(&f, vec![run], 1);

    let db = f.db.lock().unwrap();
    assert_eq!(db.runs.len(), 2);
    assert_eq!(db.runs["fixed"].trace_id, "original");
}

#[test]
fn a_trigger_environment_tags_restrict_the_tasks_it_starts() {
    let f = fixture("trigger-tags");
    let mut run = queued("triggered");
    run.required_tags = vec!["gpu".into()];

    activate(&f, vec![run], 1);

    let db = f.db.lock().unwrap();
    let started = db.runs.values().next().expect("the trigger started a run");
    let installs: Vec<_> = started
        .scenario
        .tasks
        .iter()
        .filter(|t| t.action == moxidize_core::action::TestActionType::Install)
        .collect();
    assert!(!installs.is_empty());
    for task in installs {
        assert!(
            !task.target_environments.is_empty()
                && task
                    .target_environments
                    .iter()
                    .all(|e| e.tags.iter().any(|t| t == "gpu")),
            "task {} must require the gpu tag",
            task.id
        );
    }
}

#[test]
fn ignore_fresh_clears_requires_fresh_machine_for_that_run_only() {
    let f = fixture("ignorefresh");
    let yaml = EXPECTS_VERSION
        .replace("name: expects", "name: fresh")
        .replace(
            "  - name: s\n    phases:",
            "  - name: s\n    execution:\n      requires_fresh_machine: true\n    phases:",
        );
    let s: TestScenario = serde_yaml::from_str(&yaml).unwrap();
    assert!(s.scenes[0].execution.requires_fresh_machine, "fixture");
    f.db.lock().unwrap().scenarios.insert(s.name.clone(), s);

    let normal = f
        .service
        .start_scenario_with_lab("fresh".into(), None)
        .unwrap();
    let ignored = f
        .service
        .start_scenario_ignoring_fresh("fresh".into(), None, vec![])
        .unwrap();
    let db = f.db.lock().unwrap();
    assert!(db.runs[&normal]
        .scenario
        .tasks
        .iter()
        .any(|t| t.requires_fresh_machine));
    assert!(!db.runs[&normal].ignore_fresh);
    assert!(db.runs[&ignored]
        .scenario
        .tasks
        .iter()
        .all(|t| !t.requires_fresh_machine));
    assert!(db.runs[&ignored].ignore_fresh);
    assert!(build_run_summary(&ignored, &db.runs[&ignored]).ignore_fresh);
    assert!(
        db.scenarios["fresh"].scenes[0]
            .execution
            .requires_fresh_machine,
        "the stored scenario is untouched"
    );
}
