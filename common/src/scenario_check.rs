//! Pure scenario checks shared by the server (at run start) and the offline
//! `moxidize-cli validate` command. Nothing here touches the network or the disk.

use crate::{
    action::TestActionType,
    api::agent::Os,
    err::{MoxidizeError, MoxidizeResult},
    parameters::{ScenarioParameters, TestParameter},
    profile::{OsBuckets, ProfileSet},
    scenario::TestScenario,
    variables::ScenarioVariables,
};

/// Action names the scenario uses but does not define (a typo, or a custom action that
/// was never declared under `actions:`). Nothing can run them: the agent would fail the
/// task mid-run, so a run is refused at start instead.
pub fn unknown_custom_actions(scenario: &TestScenario) -> Vec<String> {
    let known: std::collections::BTreeSet<&str> =
        scenario.actions.iter().map(|a| a.name.as_str()).collect();
    let mut unknown = std::collections::BTreeSet::new();
    let mut check = |action: &TestActionType| {
        if let TestActionType::Custom(name) = action {
            if !known.contains(name.as_str()) {
                unknown.insert(name.clone());
            }
        }
    };
    for scene in &scenario.scenes {
        for phase in &scene.phases {
            check(phase.action());
        }
    }
    let prep = &scenario.scene_preparation;
    for bucket in [
        &prep.before,
        &prep.before_phase,
        &prep.before_last,
        &prep.after_first,
        &prep.after_phase,
        &prep.after,
        &prep.cleanup,
    ] {
        for action in &bucket.actions {
            check(action);
        }
    }
    unknown.into_iter().collect()
}

/// Returns the required parameter keys for a built-in action type.
pub fn required_params_for(action: &TestActionType) -> &'static [&'static str] {
    match action {
        TestActionType::Install | TestActionType::Uninstall | TestActionType::InstallWithError => {
            &["$installer"]
        }
        TestActionType::RestartService
        | TestActionType::StopService
        | TestActionType::StartService
        | TestActionType::ServiceIsRunning => &["$service"],
        TestActionType::Execute => &["command"],
        TestActionType::WatchLog | TestActionType::WatchLogStop => &["watchlog_file"],
        TestActionType::UploadArtifact => &["artifact_location", "artifact_name"],
        TestActionType::Download => &["artifact_name"],
        TestActionType::StartMetricsForProcess => &["pid"],
        TestActionType::StartMetricsForService => &["$service", "metric_sample_freq"],
        TestActionType::StopMetricsForService => {
            &["$service", "metric_max_avg_ram", "metric_max_avg_cpu"]
        }
        TestActionType::CleanAppFolder => &["app_folder"],
        TestActionType::SetEnvVar => &["name", "value"],
        TestActionType::DeleteEnvVar => &["name"],
        TestActionType::WaitForCondition => &["command", "timeout_ms"],
        TestActionType::AssertFile => &["path"],
        TestActionType::RunScript => &["script"],
        TestActionType::SetRegistryKey => &["key_path", "value_name"],
        _ => &[],
    }
}

/// The variables an agent of one OS sees: global, then that OS's bucket on top.
pub fn variables_for(
    variables: &crate::variables::ScenarioVariables,
    os: Option<&Os>,
) -> crate::variables::TestVariables {
    let mut map = variables.global.0.clone();
    match os {
        Some(Os::Windows) => map.extend(variables.windows.0.clone()),
        Some(Os::Linux) => map.extend(variables.linux.0.clone()),
        _ => {}
    }
    // A variable may refer to another (`app-${version}.msi`): hand out the final values.
    let mut resolved = crate::variables::TestVariables(map);
    resolved.resolve_references();
    resolved
}

pub fn expand(text: &str, vars: &crate::variables::TestVariables) -> String {
    let mut out = text.to_string();
    crate::parameters::interpolate_text(&mut out, vars);
    out
}

/// `${name}` references in parameter values that no variable defines, one message each.
/// The agent leaves such a reference literal, so the run would fail far from the cause.
/// `arch`, `os` and `hostname` are filled in by each agent and are not reported.
pub fn unresolved_references(
    scenario: &TestScenario,
    variables: &crate::variables::ScenarioVariables,
) -> Vec<String> {
    let params = &scenario.parameters;
    let mut out = Vec::new();
    for (label, os, bucket) in [
        ("any machine", None, &params.global),
        ("Windows", Some(&Os::Windows), &params.windows),
        ("Linux", Some(&Os::Linux), &params.linux),
    ] {
        let vars = variables_for(variables, os);
        for (key, value) in bucket.0.iter() {
            let TestParameter::Text(raw) = value else {
                continue;
            };
            let text = expand(raw, &vars);
            let mut rest = text.as_str();
            while let Some(start) = rest.find("${") {
                let after = &rest[start + 2..];
                let Some(end) = after.find('}') else { break };
                let name = &after[..end];
                let builtin =
                    ["arch", "os", "hostname"].contains(&name) || name.starts_with("lab:");
                if !builtin {
                    let msg = format!(
                        "parameter '{key}' ({label}) uses ${{{name}}} but no variable defines it"
                    );
                    if !out.contains(&msg) {
                        out.push(msg);
                    }
                }
                rest = &after[end + 1..];
            }
        }
    }
    out
}

/// Validates that required parameters for all built-in actions in a scenario are present
/// in the merged parameter set (scenario + lab). Returns `InvalidInput` with all missing
/// parameters listed if any are absent.
pub fn validate_scenario(
    scenario: &TestScenario,
    params: &ScenarioParameters,
) -> MoxidizeResult<()> {
    let errors = missing_required_params(scenario, params);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(MoxidizeError::InvalidInput(format!(
            "Scenario '{}' has {} missing parameter(s):\n{}",
            scenario.name,
            errors.len(),
            errors.join("\n")
        )))
    }
}

/// One message per built-in action whose required parameter is in no bucket.
pub fn missing_required_params(
    scenario: &TestScenario,
    params: &ScenarioParameters,
) -> Vec<String> {
    let all_keys: std::collections::BTreeSet<&str> = params
        .global
        .0
        .keys()
        .chain(params.windows.0.keys())
        .chain(params.linux.0.keys())
        .map(|s| s.as_str())
        .collect();

    let mut errors: Vec<String> = Vec::new();

    let mut check = |action: &TestActionType, context: &str| {
        for &param in required_params_for(action) {
            if !all_keys.contains(param) {
                let action_name: &str = action.into();
                errors.push(format!(
                    "{}: '{}' requires parameter '{}'",
                    context, action_name, param
                ));
            }
        }
    };

    for scene in &scenario.scenes {
        let ctx = format!("scene '{}'", scene.name);
        for phase in &scene.phases {
            check(phase.action(), &ctx);
        }
    }
    let prep = &scenario.scene_preparation;
    for (label, bucket) in [
        ("before", &prep.before),
        ("before_phase", &prep.before_phase),
        ("before_last", &prep.before_last),
        ("after_first", &prep.after_first),
        ("after_phase", &prep.after_phase),
        ("after", &prep.after),
        ("cleanup", &prep.cleanup),
    ] {
        let ctx = format!("scene_preparation.{}", label);
        for action in &bucket.actions {
            check(action, &ctx);
        }
    }

    errors
}

fn defines(variables: &ScenarioVariables, name: &str) -> bool {
    variables.buckets().iter().any(|b| b.contains_key(name))
}

/// Variables the scenario defines itself, in its own buckets or in any laboratory.
fn defined_by_scenario(scenario: &TestScenario, name: &str) -> bool {
    defines(&scenario.variables, name)
        || scenario
            .laboratories
            .iter()
            .any(|l| defines(&l.variables, name))
}

/// For each profile of `set`, the variables of `scenario.required_variables` that neither
/// the profile (with everything it extends) nor the scenario itself define.
/// Informational: a run combines several profiles and `--var` overrides.
pub fn profile_variable_gaps(
    scenario: &TestScenario,
    set: &ProfileSet,
) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for name in set.names() {
        let Ok(chain) = set.resolve(std::slice::from_ref(&name)) else {
            continue;
        };
        let missing: Vec<String> = scenario
            .required_variables
            .iter()
            .filter(|req| {
                !defined_by_scenario(scenario, req)
                    && !chain.iter().any(|p| defines(&p.variables, req))
            })
            .cloned()
            .collect();
        if !missing.is_empty() {
            out.push((name, missing));
        }
    }
    out
}

/// Required variables the scenario does not define itself: a run needs a profile or
/// `--var` for each of them.
pub fn externally_required_variables(scenario: &TestScenario) -> Vec<String> {
    scenario
        .required_variables
        .iter()
        .filter(|r| !defined_by_scenario(scenario, r))
        .cloned()
        .collect()
}

/// Parameter sets of one `HttpCall` custom action as an agent would see them: the global
/// parameters alone, and with each OS bucket on top.
fn http_call_variants(
    a: &crate::action::CustomAction,
) -> Vec<(&'static str, crate::parameters::TestParameters)> {
    let mut out = Vec::new();
    for (label, bucket) in [
        ("", None),
        ("Windows", Some(&a.parameters.windows)),
        ("Linux", Some(&a.parameters.linux)),
    ] {
        if bucket.is_some_and(|b| b.inner().is_empty()) {
            continue;
        }
        let mut p = a.parameters.global.clone();
        if let Some(b) = bucket {
            for (k, v) in b.inner() {
                p.insert(k, v.clone());
            }
        }
        out.push((label, p));
    }
    out
}

/// Names of the custom actions the scenes and the scene preparation actually run.
fn used_action_names(scenario: &TestScenario) -> std::collections::BTreeSet<String> {
    let mut used = std::collections::BTreeSet::new();
    let mut add = |a: &TestActionType| {
        if let TestActionType::Custom(name) = a {
            used.insert(name.clone());
        }
    };
    for scene in &scenario.scenes {
        for phase in &scene.phases {
            add(phase.action());
        }
    }
    let prep = &scenario.scene_preparation;
    for bucket in [
        &prep.before,
        &prep.before_phase,
        &prep.before_last,
        &prep.after_first,
        &prep.after_phase,
        &prep.after,
        &prep.cleanup,
    ] {
        bucket.actions.iter().for_each(&mut add);
    }
    used
}

/// The `HttpCall` custom actions a run of this scenario uses. A scenario group shares its
/// actions with every sibling, so one the scenario never runs (and whose variables it may not
/// define) must not stop the run.
fn http_call_actions(
    scenario: &TestScenario,
) -> impl Iterator<Item = &crate::action::CustomAction> {
    let used = used_action_names(scenario);
    scenario
        .actions
        .iter()
        .filter(move |a| a.action == TestActionType::HttpCall && used.contains(&a.name))
}

/// Variable names the scenario's `HttpCall` actions save (`capture` and `poll.capture`).
pub fn captured_names(scenario: &TestScenario) -> Vec<String> {
    use crate::action::http::{HTTP_CAPTURE, HTTP_POLL};
    let mut names = Vec::new();
    for action in http_call_actions(scenario) {
        for bucket in [
            &action.parameters.global,
            &action.parameters.windows,
            &action.parameters.linux,
        ] {
            if let Some(TestParameter::Obj(m)) = bucket.get(HTTP_CAPTURE) {
                names.extend(m.keys().cloned());
            }
            if let Some(TestParameter::Obj(poll)) = bucket.get(HTTP_POLL) {
                if let Some(TestParameter::Obj(m)) = poll.get("capture") {
                    names.extend(m.keys().cloned());
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

fn has_placeholder(p: &TestParameter) -> bool {
    match p {
        TestParameter::Text(t) => t.contains("${"),
        TestParameter::Obj(m) => m.values().any(has_placeholder),
        TestParameter::Vec(v) => v.iter().any(has_placeholder),
        _ => false,
    }
}

/// `HttpCall` actions whose parameters cannot be parsed, so a typo (`expect_staus`,
/// `poll.macth`, a bad condition) fails at start and not on a pool machine. Values that still
/// hold a `${variable}` and must have another type once expanded (`json`, durations, counts)
/// are not checked.
pub fn http_call_problems(scenario: &TestScenario) -> Vec<String> {
    use crate::action::http::HttpCallSpec;
    const TYPED: &[&str] = &[
        "json",
        "timeout",
        "retry_delay",
        "reuse_margin",
        "retries",
        "max_body",
        "expect_status",
        "retry_safe",
        "follow_redirects",
        "tls_insecure",
    ];
    let mut out = Vec::new();
    for action in http_call_actions(scenario) {
        let variants = http_call_variants(action);
        let any_url = variants.iter().any(|(_, p)| p.contains_key("url"));
        if !any_url {
            out.push(format!("HttpCall '{}': `url` is required", action.name));
            continue;
        }
        for (os, params) in variants {
            if !params.contains_key("url") {
                continue;
            }
            let mut params = params;
            let skip: Vec<String> = params
                .inner()
                .iter()
                .filter(|(k, v)| TYPED.contains(&k.as_str()) && has_placeholder(v))
                .map(|(k, _)| k.clone())
                .collect();
            let kept: std::collections::BTreeMap<String, TestParameter> = params
                .inner()
                .iter()
                .filter(|(k, _)| !skip.contains(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            params = crate::parameters::TestParameters::new();
            for (k, v) in kept {
                params.insert(&k, v);
            }
            if let Err(e) = HttpCallSpec::try_from(&params) {
                let os = if os.is_empty() {
                    String::new()
                } else {
                    format!(" ({os})")
                };
                out.push(format!("HttpCall '{}'{os}: {e}", action.name));
            }
        }
    }
    out
}

/// `${name}` in `HttpCall` parameters that no variable defines and no earlier call saves, one
/// message each. `defined` holds the names the run gets from the scenario, laboratories,
/// profiles and machine environments; `arch`, `os`, `hostname` and `lab:` are filled in later.
pub fn http_call_unresolved(
    scenario: &TestScenario,
    defined: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    fn texts<'a>(p: &'a TestParameter, out: &mut Vec<&'a str>) {
        match p {
            TestParameter::Text(t) => out.push(t),
            TestParameter::Obj(m) => m.values().for_each(|v| texts(v, out)),
            TestParameter::Vec(v) => v.iter().for_each(|v| texts(v, out)),
            _ => {}
        }
    }
    let saved = captured_names(scenario);
    let mut out = Vec::new();
    for action in http_call_actions(scenario) {
        let mut found = Vec::new();
        for bucket in [
            &action.parameters.global,
            &action.parameters.windows,
            &action.parameters.linux,
        ] {
            for v in bucket.inner().values() {
                texts(v, &mut found);
            }
        }
        for text in found {
            let mut rest = text;
            while let Some(start) = rest.find("${") {
                let after = &rest[start + 2..];
                let Some(end) = after.find('}') else { break };
                let name = &after[..end];
                let known = ["arch", "os", "hostname"].contains(&name)
                    || name.starts_with("lab:")
                    || defined.contains(name)
                    || saved.iter().any(|s| s == name);
                let msg = format!(
                    "HttpCall '{}' uses ${{{name}}} but no variable defines it and no call saves it",
                    action.name
                );
                if !known && !out.contains(&msg) {
                    out.push(msg);
                }
                rest = &after[end + 1..];
            }
        }
    }
    out
}

/// Every variable name a scenario's laboratories, machine environments and top level define,
/// in any OS bucket.
pub fn defined_variable_names(
    scenario: &TestScenario,
    lab: Option<&crate::scenario::LaboratoryConfig>,
) -> std::collections::BTreeSet<String> {
    let mut vars = scenario.merge_variables_with_lab(lab);
    for spec in scenario.machine_profiles.values() {
        for environment in &spec.environments {
            vars = vars.overlay_text(&environment.variables);
        }
    }
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for bucket in [&vars.global, &vars.windows, &vars.linux] {
        names.extend(bucket.inner().keys().cloned());
    }
    names.extend(scenario.required_variables.iter().cloned());
    names
}

#[cfg(test)]
mod http_call_check_tests {
    use super::*;

    fn scenario(yaml: &str) -> TestScenario {
        serde_yaml::from_str(yaml).unwrap()
    }

    const BASE: &str = r#"
name: t
description: d
variables: { host: h }
parameters: {}
files: []
scene_preparation: {}
actions:
  - name: Login
    action: HttpCall
    parameters:
      url: "https://${host}/x"
      capture: { tok: /t }
  - name: Use
    action: HttpCall
    parameters:
      url: "https://${host}/y/${tok}"
      timeout: "${wait}"
      json: "{\"n\": ${count}}"
      poll: { match: { /s: ok } }
scenes:
  - name: s
    phases: [Login, Use]
"#;

    #[test]
    fn a_valid_scenario_has_no_problems() {
        let s = scenario(BASE);
        assert!(
            http_call_problems(&s).is_empty(),
            "{:?}",
            http_call_problems(&s)
        );
        assert_eq!(captured_names(&s), vec!["tok".to_string()]);
    }

    #[test]
    fn an_action_the_scenario_never_runs_is_not_checked() {
        let yaml = BASE.replace("phases: [Login, Use]", "phases: [Login]");
        let s = scenario(&yaml);
        // `Use` has undefined variables but no scene runs it.
        assert!(http_call_unresolved(&s, &defined_variable_names(&s, None)).is_empty());
        assert_eq!(captured_names(&s), vec!["tok".to_string()]);
    }

    #[test]
    fn typos_are_reported_per_action() {
        let s =
            scenario(&BASE.replace("poll: { match: { /s: ok } }", "poll: { macth: { /s: ok } }"));
        let p = http_call_problems(&s);
        assert_eq!(p.len(), 1, "{p:?}");
        assert!(p[0].contains("'Use'") && p[0].contains("macth"), "{p:?}");
        let s = scenario(&BASE.replace("url: \"https://${host}/x\"", "uri: x"));
        assert!(http_call_problems(&s)
            .iter()
            .any(|m| m.contains("'Login'") && m.contains("url")));
    }

    #[test]
    fn unknown_variables_are_reported_but_saved_and_defined_ones_are_not() {
        let s = scenario(BASE);
        let defined = defined_variable_names(&s, None);
        let p = http_call_unresolved(&s, &defined);
        // `wait` and `count` are defined by nobody.
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(p.iter().any(|m| m.contains("${wait}")));
        assert!(p.iter().any(|m| m.contains("${count}")));
        assert!(!p
            .iter()
            .any(|m| m.contains("${tok}") || m.contains("${host}")));
    }
}
