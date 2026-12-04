//! Checks on the scenarios shipped in `scenarios/`, so a typo is caught by `cargo test`
//! and not mid-run on real machines (an unknown action name parses as a custom action
//! and only fails at run time).
#![cfg(test)]

use std::collections::BTreeSet;

use moxidize_core::{
    action::TestActionType,
    scenario::{LaboratoryConfig, TestScenario},
    tasks::AgentTask,
};
use serde_json::{json, Value};

use crate::{
    domains::scenario::CalculatedScenario,
    services::expectations::{evaluate, Expectation, ObservedExchange, Verdict},
};

const SAMPLE: &str = include_str!("../../../scenarios/traffic_expectations.yaml");

fn scenario() -> TestScenario {
    serde_yaml::from_str(SAMPLE).expect("traffic_expectations.yaml parses")
}

fn lab<'a>(s: &'a TestScenario, id: &str) -> &'a LaboratoryConfig {
    s.laboratories
        .iter()
        .find(|l| l.id == id)
        .unwrap_or_else(|| panic!("lab {id} missing"))
}

fn expectations(calc: &CalculatedScenario) -> Vec<&AgentTask> {
    calc.tasks
        .iter()
        .filter(|t| {
            matches!(
                t.action,
                TestActionType::HttpRequest | TestActionType::HttpResponse
            )
        })
        .collect()
}

#[test]
fn it_has_both_labs_and_each_needs_a_pool_machine() {
    let s = scenario();
    let ids: Vec<&str> = s.laboratories.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["linux", "windows",]);
    for l in &s.laboratories {
        assert!(
            l.agents.iter().any(|a| a.required),
            "lab {} has no required agent slot",
            l.id
        );
    }
}

#[test]
fn every_action_name_is_a_built_in_or_a_defined_custom_action() {
    let s = scenario();
    let custom: BTreeSet<&str> = s.actions.iter().map(|a| a.name.as_str()).collect();
    let mut used: Vec<TestActionType> = Vec::new();
    for scene in &s.scenes {
        used.extend(scene.phases.iter().map(|p| p.action().clone()));
    }
    for set in [&s.scene_preparation.before, &s.scene_preparation.cleanup] {
        used.extend(set.actions.iter().cloned());
    }
    assert!(!used.is_empty());
    for action in used {
        if let TestActionType::Custom(name) = &action {
            assert!(
                custom.contains(name.as_str()),
                "'{name}' is neither a built-in action nor defined in `actions:`"
            );
        }
    }
    // A custom action must not itself be an unknown name: that is the typo case.
    for a in &s.actions {
        assert!(
            !matches!(a.action, TestActionType::Custom(_)),
            "custom action '{}' has an unrecognised `action:` {:?}",
            a.name,
            a.action
        );
    }
}

fn variable_refs(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        if let Some(j) = after.find('}') {
            out.push(after[..j].to_string());
            rest = &after[j + 1..];
        } else {
            break;
        }
    }
    out
}

#[test]
fn every_variable_reference_is_declared() {
    let s = scenario();
    let mut declared: BTreeSet<String> = BTreeSet::new();
    declared.extend(s.variables.global.0.keys().cloned());
    declared.extend(s.variables.linux.0.keys().cloned());
    declared.extend(s.variables.windows.0.keys().cloned());
    for l in &s.laboratories {
        declared.extend(l.variables.global.0.keys().cloned());
        declared.extend(l.variables.linux.0.keys().cloned());
        declared.extend(l.variables.windows.0.keys().cloned());
        declared.extend(l.files.keys().cloned());
    }
    let text = serde_json::to_string(&s.actions).unwrap();
    let refs = variable_refs(&text);
    assert!(!refs.is_empty());
    for r in refs {
        assert!(
            declared.contains(&r),
            "${{{r}}} is not declared in `variables:` or a laboratory"
        );
    }
}

#[test]
fn files_the_scenario_downloads_or_installs_are_declared() {
    let s = scenario();
    // Installers are chosen per lab; the CA name is a variable. All must be listed so
    // the operator knows what to put in the file store.
    let files: BTreeSet<&str> = s.files.iter().map(String::as_str).collect();
    for lab in &s.laboratories {
        for params in [&lab.overrides.linux, &lab.overrides.windows] {
            if let Some(v) = params.get("$installer") {
                let name: String = v.try_into().unwrap();
                assert!(
                    files.contains(name.as_str()),
                    "{name} (lab {}) is not in `files:`",
                    lab.id
                );
            }
        }
    }
    let ca: String = (&s.variables.global.0["ca_file"]).try_into().unwrap();
    assert!(files.contains(ca.as_str()));
}

#[test]
fn expectations_keep_their_parameters_and_all_parse() {
    let s = scenario();
    let calc = CalculatedScenario::from_scenario(&s, Some(lab(&s, "linux")));
    let exp = expectations(&calc);
    assert_eq!(
        exp.len(),
        5,
        "register, heartbeats, log uploads, no server errors, client id on requests"
    );
    for task in exp {
        let parsed = Expectation::from_task(task);
        assert!(
            parsed.is_ok(),
            "task {} ({:?}) is misconfigured: {:?}",
            task.id,
            task.action,
            parsed.err()
        );
    }
}

#[test]
fn the_observation_scene_waits_for_every_expectation() {
    let s = scenario();
    let calc = CalculatedScenario::from_scenario(&s, None);
    let observe_scene = calc
        .scenes
        .iter()
        .find(|(_, n)| n.starts_with("Talks"))
        .map(|(i, _)| *i)
        .unwrap();
    let in_scene: Vec<&AgentTask> = calc
        .tasks
        .iter()
        .filter(|t| t.scene_id == observe_scene && !t.preparation)
        .collect();
    let server = in_scene
        .iter()
        .filter(|t| {
            matches!(
                t.action,
                TestActionType::HttpRequest | TestActionType::HttpResponse
            )
        })
        .count();
    assert_eq!(
        (in_scene.len(), server),
        (6, 5),
        "WatchLog plus five expectations"
    );
    let phases: BTreeSet<u32> = in_scene.iter().map(|t| t.phase_index).collect();
    assert_eq!(phases.len(), 6, "one phase each, so they resolve in order");
}

// ── The scripts, against what an application really exchanges ──────────────────

fn exchange(
    seq: u64,
    method: &str,
    path: &str,
    status: u16,
    req_headers: &[(&str, &str)],
    response: Value,
) -> ObservedExchange {
    ObservedExchange {
        seq,
        ts_ms: 1_000 * seq as i64,
        method: method.into(),
        path: path.into(),
        status,
        request_headers: req_headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        response_json: Some(response),
        ..Default::default()
    }
}

fn healthy_conversation() -> Vec<ObservedExchange> {
    let id = [("x-client-id", "5b1c0f1e-app")];
    vec![
        exchange(1, "POST", "/api/ping", 200, &[], json!({})),
        exchange(
            2,
            "POST",
            "/api/register",
            200,
            &[],
            json!({"id": "5b1c0f1e-app", "api_key": "k", "token": "t", "config": {}}),
        ),
        exchange(
            3,
            "POST",
            "/api/heartbeat",
            200,
            &id,
            json!({"vaccines": []}),
        ),
        exchange(
            4,
            "POST",
            "/api/heartbeat",
            200,
            &id,
            json!({"vaccines": []}),
        ),
        exchange(5, "POST", "/api/logs", 200, &id, json!({})),
        exchange(
            6,
            "POST",
            "/api/heartbeat",
            200,
            &id,
            json!({"vaccines": []}),
        ),
    ]
}

fn verdicts(conversation: &[ObservedExchange], now: i64) -> Vec<(String, Verdict)> {
    let s = scenario();
    let calc = CalculatedScenario::from_scenario(&s, Some(lab(&s, "linux")));
    let refs: Vec<&ObservedExchange> = conversation.iter().collect();
    expectations(&calc)
        .into_iter()
        .map(|t| {
            let e = Expectation::from_task(t).unwrap();
            let v = evaluate(&e, &refs, 0, now);
            (
                format!(
                    "{:?} {}",
                    t.action,
                    e.match_path.clone().unwrap_or_else(|| "*".into())
                ),
                v,
            )
        })
        .collect()
}

#[test]
fn a_healthy_agent_satisfies_every_expectation() {
    // After the longest window (120 s) so the windowed 'all' expectations settle.
    for (name, v) in verdicts(&healthy_conversation(), 121_000) {
        assert!(
            matches!(v, Verdict::Pass(_)),
            "{name} should pass for a healthy agent, got {v:?}"
        );
    }
}

#[test]
fn registration_that_never_gets_a_token_fails_with_the_exchange_as_evidence() {
    let mut c = healthy_conversation();
    c[1] = exchange(
        2,
        "POST",
        "/api/register",
        401,
        &[],
        json!({"error": "bad key"}),
    );
    let results = verdicts(&c, 121_000);
    let register = results
        .iter()
        .find(|(n, _)| n.contains("/api/register"))
        .unwrap();
    match &register.1 {
        Verdict::Fail(o) => assert_eq!(o.failing_seqs, vec![2]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_dispatcher_error_fails_the_no_server_errors_window_immediately() {
    let mut c = healthy_conversation();
    c.push(exchange(
        7,
        "POST",
        "/api/telemetry",
        503,
        &[("x-client-id", "x")],
        json!({}),
    ));
    let results = verdicts(&c, 5_000);
    let watch = results
        .iter()
        .find(|(n, _)| n.ends_with(" *") && n.starts_with("HttpResponse"))
        .unwrap();
    assert!(
        matches!(&watch.1, Verdict::Fail(o) if o.failing_seqs == vec![7]),
        "{watch:?}"
    );
}

#[test]
fn requests_without_a_client_id_header_fail_the_identity_expectation() {
    let mut c = healthy_conversation();
    c[2] = exchange(3, "POST", "/api/heartbeat", 200, &[], json!({}));
    let results = verdicts(&c, 31_000);
    let ident = results
        .iter()
        .find(|(n, _)| n.starts_with("HttpRequest"))
        .unwrap();
    assert!(
        matches!(&ident.1, Verdict::Fail(o) if o.failing_seqs == vec![3]),
        "{ident:?}"
    );
}

#[test]
fn an_agent_that_never_heartbeats_times_out() {
    let c = vec![healthy_conversation().remove(1)];
    let results = verdicts(&c, 121_000);
    let hb = results
        .iter()
        .find(|(n, _)| n.contains("/api/heartbeat") && n.starts_with("HttpResponse"))
        .unwrap();
    assert!(matches!(&hb.1, Verdict::Fail(o) if o.passed == 0), "{hb:?}");
}

// ── The multi-file sample group (scenarios/multi_file/) ─────────────────────────

fn group() -> moxidize_core::scenario_loader::LoadReport {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scenarios/multi_file");
    moxidize_core::scenario_loader::load_scenarios(&dir)
}

#[test]
fn the_multi_file_sample_loads_both_scenarios_and_not_its_base() {
    let g = group();
    assert!(g.errors.is_empty(), "{:?}", g.errors);
    let names: Vec<&str> = g
        .scenarios
        .iter()
        .map(|l| l.scenario.name.as_str())
        .collect();
    assert_eq!(names, ["Multi-file smoke", "Multi-file service restart"]);
    assert!(g
        .scenarios
        .iter()
        .all(|l| l.base.as_deref() == Some("main.yaml")));
}

#[test]
fn the_multi_file_scenarios_inherit_the_base_and_override_what_they_redefine() {
    let g = group();
    let smoke = &g.scenarios[0].scenario;
    assert!(smoke.actions.iter().any(|a| a.name == "CleanFolders"));
    assert_eq!(smoke.files, ["MyApp.msi", "myapp.deb"]);
    assert!(smoke.machine_profiles.contains_key("smoke_once"));
    assert_eq!(smoke.laboratories[0].id, "default");
    assert_eq!(smoke.scene_preparation.phase_timeout.as_secs(), 30);

    let restart = &g.scenarios[1].scenario;
    let install: &std::collections::BTreeMap<String, moxidize_core::parameters::TestParameter> =
        restart
            .parameters
            .linux
            .get("install_parameters")
            .unwrap()
            .try_into()
            .unwrap();
    assert_eq!(
        String::try_from(install.get("SERVER").unwrap()).unwrap(),
        "10.0.0.9:443"
    );
    assert_eq!(
        String::try_from(install.get("MODE").unwrap()).unwrap(),
        "normal",
        "nested sibling inherited"
    );
    assert_eq!(restart.scene_preparation.phase_timeout.as_secs(), 60);
    assert_eq!(
        restart.scene_preparation.before.actions.len(),
        2,
        "untouched bucket inherited"
    );
    // The smoke scenario is unaffected by its sibling's override.
    let smoke_install: &std::collections::BTreeMap<
        String,
        moxidize_core::parameters::TestParameter,
    > = smoke
        .parameters
        .linux
        .get("install_parameters")
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        String::try_from(smoke_install.get("SERVER").unwrap()).unwrap(),
        "10.0.0.1:443"
    );
}

#[test]
fn the_multi_file_scenarios_only_use_actions_that_exist() {
    for l in group().scenarios {
        let custom: BTreeSet<&str> = l.scenario.actions.iter().map(|a| a.name.as_str()).collect();
        let mut used: Vec<TestActionType> = l
            .scenario
            .scenes
            .iter()
            .flat_map(|sc| sc.phases.iter().map(|p| p.action().clone()))
            .collect();
        for set in [
            &l.scenario.scene_preparation.before,
            &l.scenario.scene_preparation.cleanup,
        ] {
            used.extend(set.actions.iter().cloned());
        }
        for a in used {
            if let TestActionType::Custom(n) = &a {
                assert!(
                    custom.contains(n.as_str()),
                    "{}: '{n}' is neither built in nor defined",
                    l.source
                );
            }
        }
    }
}

// ── Profiles ──────────────────────────────────────────────────────────────────

const VERSIONED: &str = include_str!("../../../scenarios/versioned_install.yaml");

fn sample_profiles() -> moxidize_core::profile::ProfileLoad {
    moxidize_core::profile::load_profiles(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../profiles"),
    )
}

#[test]
fn the_sample_profiles_all_load() {
    let load = sample_profiles();
    assert!(load.errors.is_empty(), "{:?}", load.errors);
    assert_eq!(
        load.set.names(),
        vec!["release-1.2.0", "release-1.3.0", "staging"]
    );
}

#[test]
fn the_versioned_template_is_complete_with_a_release_and_the_default_environment() {
    let mut s: TestScenario = serde_yaml::from_str(VERSIONED).unwrap();
    assert_eq!(s.required_variables, ["version"]);
    let load = sample_profiles();
    // What a run does: default profiles, then the one named on the command line.
    let mut names = s.default_profiles.clone();
    names.push("release-1.3.0".to_string());
    let chain = load.set.resolve(&names).unwrap();
    moxidize_core::profile::apply_profiles(&mut s, None, &chain);
    let merged = s.merge_variables_with_lab(None);
    let missing = crate::domains::scenario::unresolved_references(&s, &merged);
    assert!(missing.is_empty(), "{missing:?}");

    let windows = merged.windows.0.clone();
    let mut vars = merged.global.0.clone();
    vars.extend(windows);
    let text = |k: &str| match vars.get(k) {
        Some(moxidize_core::parameters::TestParameter::Text(t)) => t.clone(),
        other => panic!("{k}: {other:?}"),
    };
    assert_eq!(text("version"), "1.3.0");
    assert_eq!(text("server"), "staging.example.com:443");

    // The installer name the agent will ask for, and the file the preflight will look for.
    let missing_files = crate::domains::scenario::missing_files(
        &s,
        &s.parameters,
        &merged,
        &Default::default(),
        &[moxidize_core::api::agent::Os::Windows],
        |_| false,
    );
    assert_eq!(missing_files.len(), 1, "{missing_files:?}");
    assert!(
        missing_files[0].contains("myapp-1.3.0-x86_64.msi"),
        "{missing_files:?}"
    );
}

#[test]
fn without_a_release_profile_the_template_is_incomplete() {
    let s: TestScenario = serde_yaml::from_str(VERSIONED).unwrap();
    let merged = s.merge_variables_with_lab(None);
    let unresolved = crate::domains::scenario::unresolved_references(&s, &merged);
    assert!(
        unresolved.iter().any(|m| m.contains("${version}")),
        "{unresolved:?}"
    );
}

// ── http_mock.yaml ─────────────────────────────────────────────────────────────

const MOCK_SAMPLE: &str = include_str!("../../../scenarios/http_mock.yaml");

fn mock_scenario() -> TestScenario {
    serde_yaml::from_str(MOCK_SAMPLE).expect("http_mock.yaml parses")
}

#[test]
fn the_mock_sample_has_valid_mock_settings() {
    use crate::services::mock::MockMode;
    let s = mock_scenario();
    let calc = CalculatedScenario::from_scenario(&s, Some(lab(&s, "linux")));
    assert_eq!(calc.mock_mode, MockMode::Only);
    assert!(calc.attribution_script.is_some());
    let problems = crate::domains::scenario::mock_problems(&s, &calc);
    assert!(problems.is_empty(), "{problems:?}");
}

#[test]
fn the_mock_sample_defines_every_action_it_uses() {
    let s = mock_scenario();
    let defined: BTreeSet<&str> = s.actions.iter().map(|a| a.name.as_str()).collect();
    for scene in &s.scenes {
        for phase in &scene.phases {
            if let TestActionType::Custom(name) = phase.action() {
                assert!(defined.contains(name.as_str()), "'{name}' is not defined");
            }
        }
    }
    for a in &s.actions {
        assert!(
            !matches!(a.action, TestActionType::Custom(_)),
            "'{}' has an unrecognised `action:` {:?}",
            a.name,
            a.action
        );
    }
}

#[test]
fn mock_phases_become_server_tasks_that_carry_their_rule_name() {
    use crate::services::mock::MockRule;
    let s = mock_scenario();
    let calc = CalculatedScenario::from_scenario(&s, Some(lab(&s, "linux")));
    let rules: Vec<&AgentTask> = calc
        .tasks
        .iter()
        .filter(|t| t.action == TestActionType::HttpMock)
        .collect();
    assert_eq!(rules.len(), 3);
    let names: Vec<String> = rules
        .iter()
        .map(|t| {
            let name: String = t.parameters.get("rule_name").unwrap().try_into().unwrap();
            MockRule::from_task(t, &name).unwrap_or_else(|e| panic!("{name}: {e}"));
            name
        })
        .collect();
    assert_eq!(
        names,
        [
            "BackendHealthy",
            "HeartbeatsFailTwice",
            "SlowBackendForOneNode"
        ]
    );
    let clear = calc
        .tasks
        .iter()
        .find(|t| t.action == TestActionType::HttpMockClear)
        .expect("a clear phase");
    assert_eq!(
        crate::services::mock::clear_names(clear).unwrap(),
        ["SlowBackendForOneNode"]
    );
}

#[test]
fn mock_tasks_are_never_dispatched_to_an_agent_and_expectations_still_parse() {
    let s = mock_scenario();
    let calc = CalculatedScenario::from_scenario(&s, Some(lab(&s, "linux")));
    for t in &calc.tasks {
        if matches!(
            t.action,
            TestActionType::HttpMock | TestActionType::HttpMockClear
        ) {
            assert!(t.scenario_context.is_none());
        }
    }
    let exp = expectations(&calc);
    assert_eq!(exp.len(), 1);
    assert!(Expectation::from_task(exp[0]).is_ok());
}

// ── README ─────────────────────────────────────────────────────────────────────

/// The first yaml block of the README's "Scenarios" section: it must stay a real,
/// valid scenario, or the README teaches something the server refuses.
#[test]
fn the_readme_scenario_example_is_a_valid_scenario() {
    const README: &str = include_str!("../../../README.md");
    let section = README
        .split("\n## Scenarios\n")
        .nth(1)
        .expect("README has a Scenarios section");
    let yaml = section
        .split("```yaml\n")
        .nth(1)
        .and_then(|b| b.split("\n```").next())
        .expect("the section has a yaml example");
    let scenario: TestScenario = serde_yaml::from_str(yaml).expect("the README example parses");
    assert!(
        crate::domains::scenario::unknown_custom_actions(&scenario).is_empty(),
        "the example uses an action it does not define"
    );
    let params = scenario.merge_parameters_with_lab(None);
    crate::domains::scenario::validate_scenario(&scenario, &params)
        .expect("the example has the parameters its actions need");
    let calc = CalculatedScenario::from_scenario(&scenario, None);
    assert!(!calc.tasks.is_empty());
    assert!(crate::domains::scenario::mock_problems(&scenario, &calc).is_empty());
}

// ── upgrade_retain.yaml ────────────────────────────────────────────────────────

const UPGRADE_RETAIN: &str = include_str!("../../../scenarios/upgrade_retain.yaml");

#[test]
fn the_upgrade_retain_sample_loads_validates_and_uses_the_new_features() {
    use moxidize_core::action::TestActionType;
    let mut s: TestScenario = serde_yaml::from_str(UPGRADE_RETAIN).expect("parses");
    assert!(s.retain_installs);
    assert_eq!(s.required_variables, ["version", "previous_version"]);
    assert!(crate::domains::scenario::unknown_custom_actions(&s).is_empty());
    let defines = |name: &str, action: TestActionType| {
        s.actions
            .iter()
            .any(|a| a.name == name && a.action == action)
    };
    assert!(defines("UpgradeToCurrent", TestActionType::Install));
    assert!(defines(
        "CollectInstalledVersion",
        TestActionType::RunScript
    ));
    assert!(defines(
        "ExpectUpgradedVersionReported",
        TestActionType::HttpRequest
    ));
    assert!(UPGRADE_RETAIN.contains("$upgrade: true"));
    assert!(UPGRADE_RETAIN.contains("save_output: installed_version.txt"));
    assert!(UPGRADE_RETAIN.contains("${version}"));

    // With the two versions supplied (as --var would) nothing is left unresolved and the
    // required parameters of every built-in action are present.
    let mut vars = moxidize_core::variables::ScenarioVariables::default();
    for (k, v) in [("version", "1.3.0"), ("previous_version", "1.2.0")] {
        vars.global
            .insert(k, moxidize_core::parameters::TestParameter::Text(v.into()));
    }
    moxidize_core::profile::apply_values(&mut s, None, &vars, &Default::default());
    let merged = s.merge_variables_with_lab(None);
    let unresolved = crate::domains::scenario::unresolved_references(&s, &merged);
    assert!(unresolved.is_empty(), "{unresolved:?}");
    crate::domains::scenario::validate_scenario(&s, &s.merge_parameters_with_lab(None))
        .expect("required parameters present");
}

const HTTP_FLOW: &str = include_str!("../../../scenarios/http_api_flow.yaml");

#[test]
fn the_http_flow_sample_parses_and_every_call_is_valid() {
    use moxidize_core::action::http::HttpCallSpec;
    let s: TestScenario = serde_yaml::from_str(HTTP_FLOW).expect("http_api_flow.yaml parses");
    let defined: BTreeSet<String> = s
        .variables
        .global
        .0
        .keys()
        .cloned()
        .chain(crate::services::run_variables::declared_names(&s))
        .collect();
    for a in &s.actions {
        assert_eq!(a.action, TestActionType::HttpCall, "{}", a.name);
        let params: moxidize_core::parameters::TestParameters = (&a.parameters).into();
        let spec = HttpCallSpec::try_from(&params).unwrap_or_else(|e| panic!("{}: {e}", a.name));
        // Every ${name} is a variable or something an earlier call saves.
        let text = format!("{} {:?}", spec.url, spec.headers);
        for part in text.split("${").skip(1) {
            let name = part.split('}').next().unwrap();
            assert!(defined.contains(name), "{}: ${{{name}}} is never defined", a.name);
        }
    }
    assert!(crate::services::run_variables::collisions(&s, None).is_empty());
    let cleanup = s.scenes[0].phases.last().unwrap();
    assert!(cleanup.ignore_failure(), "removal is best effort");
}
