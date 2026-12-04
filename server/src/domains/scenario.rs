use std::collections::BTreeMap;

use moxidize_core::{
    action::TestActionType,
    api::agent::{AgentRole, Os},
    err::{MoxidizeError, MoxidizeResult},
    parameters::{
        ScenarioParameters, TestParameter, TestParameters, ATTRIBUTION_SCRIPT, MOCK_MODE,
        REMOTE_SERVER,
    },
    scenario::{
        LaboratoryConfig, SceneExecutionStrategy, ScenePreparationActions, TestPhase, TestScenario,
        TestScene,
    },
    tasks::{AgentTask, TaskState, NO_PHASE_INDEX},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CalculatedScenario {
    pub name: String,
    pub remote_server: Option<String>,
    pub scenes: BTreeMap<u32, String>,
    pub tasks: Vec<AgentTask>,
    pub scenario: TestScenario,
    #[serde(default)]
    pub lab_id: Option<String>,
    #[serde(default)]
    pub lab: Option<LaboratoryConfig>,
    /// `mock_mode` parameter: whether the proxy answers this run's requests itself.
    #[serde(default)]
    pub mock_mode: crate::services::mock::MockMode,
    /// `attribution_script` parameter: Rhai that tells which agent sent a request.
    #[serde(default)]
    pub attribution_script: Option<String>,
}

use moxidize_core::scenario_check::expand;
pub use moxidize_core::scenario_check::{
    unknown_custom_actions, unresolved_references, validate_scenario, variables_for,
};

fn warn_unknown_custom_actions(scenario: &TestScenario) {
    for name in unknown_custom_actions(scenario) {
        log::warn!(
            "Scenario '{}': unknown custom action '{}' — will fail at agent execution time",
            scenario.name,
            name
        );
    }
}

/// Problems with the run's mock settings and `HttpMock` rules, found before the run
/// starts instead of when a phase reaches them: a bad `mock_mode`, an
/// `attribution_script` that does not compile, a rule that would be refused, and rules
/// in a run that never mocks.
pub fn mock_problems(scenario: &TestScenario, calculated: &CalculatedScenario) -> Vec<String> {
    use crate::services::mock::{MockMode, MockRule};
    let mut out = Vec::new();
    if let Some(v) = scenario.parameters.global.get(MOCK_MODE) {
        match String::try_from(v) {
            Ok(text) => {
                if let Err(e) = MockMode::parse(&text) {
                    out.push(e);
                }
            }
            Err(_) => out.push("parameter 'mock_mode' must be text".into()),
        }
    }
    if let Some(script) = &calculated.attribution_script {
        if let Err(e) = crate::services::expectations::compiled_ast(script) {
            out.push(format!("attribution_script: Rhai compile error: {e}"));
        }
    }
    let mut has_rules = false;
    for task in &calculated.tasks {
        if task.action != TestActionType::HttpMock {
            continue;
        }
        has_rules = true;
        let name = task
            .parameters
            .get("rule_name")
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default();
        if let Err(e) = MockRule::from_task(task, &name) {
            out.push(format!("HttpMock '{name}': {e}"));
        }
    }
    if has_rules && calculated.mock_mode == MockMode::Off {
        out.push(
            "the scenario has HttpMock phases but `mock_mode` is off: set parameter `mock_mode` to `stub` or `only`"
                .into(),
        );
    }
    out
}

/// Parameters whose value names a file in the store even when `files:` does not list it.
const FILE_PARAMETERS: &[&str] = &["$installer"];

/// Files the scenario needs that are not in the server's file store, as one message
/// per file. A parameter value counts as a needed file when it names one of the
/// scenario's `files:` or is an installer (`$installer`); `${variable}` references are
/// expanded first, with the values the run will use, so `myapp-${version}.msi` is
/// checked as `myapp-8.14.1.msi`. Only the buckets of connected agents' operating
/// systems are looked at, so a Windows-only pool is not asked for the `.deb`. A value
/// that still has a `${...}` after expansion cannot be judged and is skipped.
/// `exists` answers for a file name in the store.
pub fn missing_files(
    scenario: &TestScenario,
    params: &ScenarioParameters,
    variables: &moxidize_core::variables::ScenarioVariables,
    lab_files: &std::collections::BTreeMap<String, String>,
    agent_oses: &[Os],
    exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut targets: Vec<(
        &str,
        Option<&Os>,
        &moxidize_core::parameters::TestParameters,
    )> = vec![("any machine", None, &params.global)];
    if agent_oses.contains(&Os::Windows) {
        targets.push(("Windows", Some(&Os::Windows), &params.windows));
    }
    if agent_oses.contains(&Os::Linux) {
        targets.push(("Linux", Some(&Os::Linux), &params.linux));
    }
    // A build uploads its output during the run: it cannot be required beforehand.
    let built: std::collections::BTreeSet<&str> = scenario
        .builds
        .iter()
        .map(|b| b.output_artifact.as_str())
        .collect();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (label, os, bucket) in targets {
        let vars = variables_for(variables, os);
        let known: std::collections::BTreeSet<String> = scenario
            .files
            .iter()
            .map(String::as_str)
            .chain(lab_files.values().map(String::as_str))
            .map(|f| expand(f, &vars))
            .collect();
        for (key, value) in bucket.0.iter() {
            let TestParameter::Text(raw) = value else {
                continue;
            };
            let name = expand(raw, &vars);
            // An empty value names no file (a default each machine replaces with its own).
            if name.is_empty() || name.contains("${") {
                continue;
            }
            let is_file = known.contains(&name) || FILE_PARAMETERS.contains(&key.as_str());
            if is_file
                && !built.contains(name.as_str())
                && !exists(&name)
                && seen.insert(name.clone())
            {
                out.push(format!(
                    "'{name}' (parameter '{key}', used on {label}) is not in the server file store"
                ));
            }
        }
    }
    out
}

/// A machine environment that brings its own variables (for example the installer of its
/// distribution release): the files that machine will ask for depend on them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineVariant {
    /// Names the environment in messages: its hostnames, or its profile and position.
    pub label: String,
    pub os: Option<Os>,
    pub values: std::collections::BTreeMap<String, String>,
}

/// Every environment of the scenario's machine profiles that carries variables.
pub fn machine_variants(scenario: &TestScenario) -> Vec<MachineVariant> {
    let mut out = Vec::new();
    for (profile, spec) in &scenario.machine_profiles {
        for (i, environment) in spec.environments.iter().enumerate() {
            if environment.variables.is_empty() {
                continue;
            }
            let label = if environment.hostname.is_empty() {
                format!("{profile}[{i}]")
            } else {
                environment.hostname.join(", ")
            };
            out.push(MachineVariant {
                label,
                os: environment.os.clone(),
                values: environment.variables.clone(),
            });
        }
    }
    out
}

/// The files each machine variant needs that the store lacks, one message per file naming the
/// variant: the scenario's `files:` and the installer parameters expanded with that machine's
/// own variables over the run's. A name that keeps a `${...}` cannot be judged and is skipped.
pub fn missing_machine_files(
    scenario: &TestScenario,
    params: &ScenarioParameters,
    variables: &moxidize_core::variables::ScenarioVariables,
    lab_files: &std::collections::BTreeMap<String, String>,
    exists: impl Fn(&str) -> bool,
) -> Vec<String> {
    let built: std::collections::BTreeSet<&str> = scenario
        .builds
        .iter()
        .map(|b| b.output_artifact.as_str())
        .collect();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for variant in machine_variants(scenario) {
        let overlaid = variables.overlay_text(&variant.values);
        let vars = variables_for(&overlaid, variant.os.as_ref());
        let mut wanted: Vec<(String, String)> = scenario
            .files
            .iter()
            .chain(lab_files.values())
            .map(|f| (expand(f, &vars), "files".to_string()))
            .collect();
        let bucket = match variant.os {
            Some(Os::Windows) => &params.windows,
            Some(Os::Linux) => &params.linux,
            _ => &params.global,
        };
        for (key, value) in bucket.0.iter().chain(params.global.0.iter()) {
            if let TestParameter::Text(raw) = value {
                if FILE_PARAMETERS.contains(&key.as_str()) {
                    wanted.push((expand(raw, &vars), format!("parameter '{key}'")));
                }
            }
        }
        for (name, what) in wanted {
            if name.is_empty() || name.contains("${") || built.contains(name.as_str()) {
                continue;
            }
            if !exists(&name) && seen.insert(name.clone()) {
                out.push(format!(
                    "'{name}' ({what}, used on {}) is not in the server file store",
                    variant.label
                ));
            }
        }
    }
    out
}

/// Replaces the value of every variable whose name looks like a credential.
pub fn mask_secret_values(
    values: std::collections::BTreeMap<String, String>,
) -> std::collections::BTreeMap<String, String> {
    values
        .into_iter()
        .map(|(k, v)| {
            let secret = crate::services::capture::redact::is_credential_name(&k);
            (k, if secret { "***".to_string() } else { v })
        })
        .collect()
}

impl CalculatedScenario {
    /// The agent slots the laboratory declares; none without a laboratory.
    pub fn lab_slots(&self) -> Vec<moxidize_core::scenario::LaboratoryAgentSlot> {
        self.lab
            .as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default()
    }

    pub fn from_scenario(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> Self {
        warn_unknown_custom_actions(scenario);
        let remote_server: Option<String> = match scenario.parameters.global.get(REMOTE_SERVER) {
            Some(v) => Some(v.try_into().unwrap_or_default()),
            None => None,
        };
        let lab_id = lab.map(|l| l.id.clone());
        let variables = scenario.merge_variables_with_lab(lab);
        let mock_mode = scenario
            .parameters
            .global
            .get(MOCK_MODE)
            .and_then(|v| String::try_from(v).ok())
            .and_then(|v| crate::services::mock::MockMode::parse(&v).ok())
            .unwrap_or_default();
        let attribution_script = scenario
            .parameters
            .global
            .get(ATTRIBUTION_SCRIPT)
            .and_then(|v| String::try_from(v).ok())
            .filter(|s| !s.trim().is_empty());
        let mut tasks = Vec::with_capacity(scenario.scenes.len() * 32);
        let mut scenes = BTreeMap::new();
        let mut i = 0;
        for scene in &scenario.scenes {
            scenes.insert(i, scene.name.clone());
            scene_to_tasks(scene, i, scenario, &variables, &mut tasks);
            i += 1;
        }
        if scenario.scene_preparation.cleanup.actions.is_empty() {
            // nothing to do
        } else if scenario.scenes.is_empty() {
            log::warn!(
                "Scenario '{}': cleanup actions defined but no scenes present — cleanup will be skipped",
                scenario.name
            );
        } else {
            let last_scene = scenario.scenes.len() as u32 - 1;
            // Cleanup runs where the last scene ran (`scene:N` is bound to that machine),
            // so it needs the same kind of machine. A last scene spread over several
            // machines has no single one: then cleanup goes to any agent.
            let last = &scenario.scenes[last_scene as usize];
            let cleanup_fresh = last.execution.requires_fresh_machine
                && scenario
                    .resolve_scene_machine_targets(last)
                    .map_or(true, |t| {
                        t.effective_strategy() == SceneExecutionStrategy::Singleton
                    });
            for action in &scenario.scene_preparation.cleanup.actions {
                tasks.push(AgentTask {
                    scene_id: last_scene,
                    phase_index: NO_PHASE_INDEX,
                    run_id: String::new(),
                    trace_id: String::new(),
                    action: action.clone(),
                    agent: String::new(),
                    id: tasks.len() as u32,
                    preparation: true,
                    required_role: AgentRole::RunExecutor,
                    required_os: None,
                    required_agent_id: None,
                    binding_key: format!("scene:{last_scene}"),
                    per_machine: Default::default(),
                    max_parallel: Default::default(),
                    lane: Default::default(),
                    machine_variables: Default::default(),
                    execution_strategy: SceneExecutionStrategy::Singleton,
                    target_environments: Vec::new(),
                    requires_fresh_machine: cleanup_fresh,
                    critical: false,
                    ignore_failure: true,
                    retain_installs: false,
                    limit: scenario.scene_preparation.phase_timeout.as_millis() as i64,
                    parameters: TestParameters::new(),
                    scenario_context: None,
                    state: TaskState::Pending,
                })
            }
        }
        Self {
            scenes,
            scenario: scenario.clone(),
            name: scenario.name.to_string(),
            remote_server,
            tasks,
            lab_id,
            lab: lab.cloned(),
            mock_mode,
            attribution_script,
        }
    }
}

impl From<&TestScenario> for CalculatedScenario {
    fn from(test: &TestScenario) -> Self {
        Self::from_scenario(test, None)
    }
}

/// An `HttpRequest`/`HttpResponse`/`HttpMock`/`HttpMockClear` action, written directly
/// or as a `Custom` alias, with the parameters it was declared with. The server resolves
/// these tasks (against proxied traffic, or by installing a mock rule), so their
/// parameters (the Rhai `script`, matchers, timeout, reply) must travel with the task: no
/// agent ever resolves them. `${variable}` references are expanded here with the run's
/// variables, which the server never does later; unknown names are left as they are.
/// Mock tasks also carry the alias name as `rule_name`, which later phases refer to.
fn resolve_server_action(
    scenario: &TestScenario,
    action: &TestActionType,
    variables: &moxidize_core::variables::ScenarioVariables,
    os: Option<&Os>,
) -> Option<(TestActionType, TestParameters)> {
    let (name, resolved) = match action {
        TestActionType::Custom(name) => (name, scenario.actions.iter().find(|a| &a.name == name)?),
        _ => return None,
    };
    if !matches!(
        resolved.action,
        TestActionType::HttpRequest
            | TestActionType::HttpResponse
            | TestActionType::HttpMock
            | TestActionType::HttpMockClear
    ) {
        return None;
    }
    // No agent ever sees these parameters, so `${name}` is expanded here with the
    // run's variables (profiles and overrides are already in the scenario). A name
    // that is not a variable stays literal.
    let mut parameters = resolved.parameters.global.clone();
    parameters.replace_with_vars(&variables_for(variables, os));
    if matches!(
        resolved.action,
        TestActionType::HttpMock | TestActionType::HttpMockClear
    ) {
        parameters.insert("rule_name", name.clone().into());
    }
    Some((resolved.action.clone(), parameters))
}

fn scene_to_tasks(
    scene: &TestScene,
    scene_i: u32,
    scenario: &TestScenario,
    variables: &moxidize_core::variables::ScenarioVariables,
    tasks: &mut Vec<AgentTask>,
) {
    if scene.phases.is_empty() {
        log::warn!(
            "Scenario '{}': scene '{}' has no phases — all scene tasks skipped",
            scenario.name,
            scene.name
        );
        return;
    }
    let mut i = 0;
    scene_preparation(
        &scenario.scene_preparation.before,
        scene_i,
        NO_PHASE_INDEX,
        scene,
        scenario,
        variables,
        tasks,
    );
    for phase in &scene.phases {
        scene_preparation(
            &scenario.scene_preparation.before_phase,
            scene_i,
            i,
            scene,
            scenario,
            variables,
            tasks,
        );
        if i == scene.phases.len() as u32 - 1 {
            scene_preparation(
                &scenario.scene_preparation.before_last,
                scene_i,
                i,
                scene,
                scenario,
                variables,
                tasks,
            );
        }
        phase_to_tasks(phase, scene_i, i, scene, scenario, variables, tasks);
        if i == 0 {
            scene_preparation(
                &scenario.scene_preparation.after_first,
                scene_i,
                i,
                scene,
                scenario,
                variables,
                tasks,
            );
        }
        scene_preparation(
            &scenario.scene_preparation.after_phase,
            scene_i,
            i,
            scene,
            scenario,
            variables,
            tasks,
        );
        i += 1;
    }
    scene_preparation(
        &scenario.scene_preparation.after,
        scene_i,
        NO_PHASE_INDEX,
        scene,
        scenario,
        variables,
        tasks,
    );
}
fn phase_to_tasks(
    phase: &TestPhase,
    scene_id: u32,
    phase_index: u32,
    scene: &TestScene,
    _scenario: &TestScenario,
    variables: &moxidize_core::variables::ScenarioVariables,
    tasks: &mut Vec<AgentTask>,
) {
    let scene_targets = _scenario.resolve_scene_machine_targets(scene);
    let execution_strategy = scene_targets
        .as_ref()
        .map(|targets| targets.effective_strategy())
        .unwrap_or_default();
    let target_environments = scene_targets
        .clone()
        .map(|targets| targets.environments)
        .unwrap_or_default();
    let required_os = scene_targets
        .as_ref()
        .and_then(|targets| targets.common_required_os())
        .or_else(|| scene.execution.os.clone());
    let (action, parameters) =
        resolve_server_action(_scenario, phase.action(), variables, required_os.as_ref())
            .unwrap_or_else(|| (phase.action().clone(), TestParameters::new()));
    tasks.push(AgentTask {
        scene_id,
        phase_index,
        run_id: String::new(),
        trace_id: String::new(),
        action,
        agent: String::new(),
        id: tasks.len() as u32,
        preparation: false,
        required_role: AgentRole::RunExecutor,
        required_os,
        required_agent_id: None,
        binding_key: format!("scene:{scene_id}"),
        machine_variables: Default::default(),
        execution_strategy,
        target_environments,
        requires_fresh_machine: scene.execution.requires_fresh_machine,
        per_machine: scene.execution.per_machine.unwrap_or(true),
        max_parallel: scene.execution.max_parallel,
        lane: false,
        critical: phase.is_critical(),
        ignore_failure: phase.ignore_failure(),
        retain_installs: _scenario.scene_retains_installs(scene),
        limit: phase.timeout().unwrap_or(scene.phase_timeout).as_millis() as i64,
        parameters,
        scenario_context: None,
        state: TaskState::Pending,
    });
}

fn scene_preparation(
    preps: &ScenePreparationActions,
    scene_id: u32,
    phase_index: u32,
    scene: &TestScene,
    _scenario: &TestScenario,
    variables: &moxidize_core::variables::ScenarioVariables,
    tasks: &mut Vec<AgentTask>,
) {
    let scene_targets = _scenario.resolve_scene_machine_targets(scene);
    let execution_strategy = scene_targets
        .as_ref()
        .map(|targets| targets.effective_strategy())
        .unwrap_or_default();
    let target_environments = scene_targets
        .clone()
        .map(|targets| targets.environments)
        .unwrap_or_default();
    let required_os = scene_targets
        .as_ref()
        .and_then(|targets| targets.common_required_os())
        .or_else(|| scene.execution.os.clone());
    for action in &preps.actions {
        let (action, parameters) =
            resolve_server_action(_scenario, action, variables, required_os.as_ref())
                .unwrap_or_else(|| (action.clone(), TestParameters::new()));
        tasks.push(AgentTask {
            scene_id,
            phase_index,
            run_id: String::new(),
            trace_id: String::new(),
            action,
            agent: String::new(),
            id: tasks.len() as u32,
            preparation: true,
            required_role: AgentRole::RunExecutor,
            required_os: required_os.clone(),
            required_agent_id: None,
            binding_key: format!("scene:{scene_id}"),
            machine_variables: Default::default(),
            execution_strategy: execution_strategy.clone(),
            target_environments: target_environments.clone(),
            // Same binding as the scene's phases, so the same machine: a fresh scene's
            // preparation must not bind `scene:N` to a machine that is not fresh.
            requires_fresh_machine: scene.execution.requires_fresh_machine,
            per_machine: scene.execution.per_machine.unwrap_or(true),
            max_parallel: scene.execution.max_parallel,
            lane: false,
            critical: false,
            ignore_failure: false,
            retain_installs: _scenario.scene_retains_installs(scene),
            limit: scene.phase_timeout.as_millis() as i64,
            parameters,
            scenario_context: None,
            state: TaskState::Pending,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[allow(unused_imports)]
    use moxidize_core::scenario::TestPhase;
    use moxidize_core::{
        action::TestActionType,
        parameters::{ScenarioParameters, TestParameter, TestParameters},
        scenario::{
            LaboratoryConfig, ScenePreparation, ScenePreparationActions, TestScenario, TestScene,
        },
        tasks::NO_PHASE_INDEX,
    };

    use super::{validate_scenario, CalculatedScenario};

    fn scenario_with_action(action: TestActionType) -> TestScenario {
        TestScenario {
            name: "test".into(),
            scenes: vec![TestScene {
                name: "s1".into(),
                phases: vec![action.into()],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn params_with(key: &str) -> ScenarioParameters {
        let mut p = ScenarioParameters::default();
        p.global.insert(key, TestParameter::Text("val".into()));
        p
    }

    #[test]
    fn validate_passes_when_all_required_params_present() {
        let scenario = scenario_with_action(TestActionType::Execute);
        let params = params_with("command");
        assert!(validate_scenario(&scenario, &params).is_ok());
    }

    #[test]
    fn validate_fails_when_required_param_missing() {
        let scenario = scenario_with_action(TestActionType::Execute);
        let result = validate_scenario(&scenario, &ScenarioParameters::default());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("command"),
            "error should name the missing param: {err}"
        );
    }

    #[test]
    fn validate_accumulates_multiple_missing_params() {
        let scenario = scenario_with_action(TestActionType::StartMetricsForService);
        let result = validate_scenario(&scenario, &ScenarioParameters::default());
        let err = result.unwrap_err().to_string();
        // StartMetricsForService requires $service and metric_sample_freq
        assert!(err.contains("$service"));
        assert!(err.contains("metric_sample_freq"));
    }

    #[test]
    fn validate_skips_custom_actions() {
        let scenario = TestScenario {
            name: "test".into(),
            scenes: vec![TestScene {
                name: "s1".into(),
                phases: vec![TestActionType::Custom("my_action".into()).into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(validate_scenario(&scenario, &ScenarioParameters::default()).is_ok());
    }

    #[test]
    fn validate_accepts_windows_scoped_param() {
        let scenario = scenario_with_action(TestActionType::Execute);
        let mut params = ScenarioParameters::default();
        params
            .windows
            .insert("command", TestParameter::Text("cmd".into()));
        assert!(validate_scenario(&scenario, &params).is_ok());
    }

    #[test]
    fn from_scenario_skips_cleanup_when_no_scenes() {
        let scenario = TestScenario {
            name: "no-scenes".into(),
            scene_preparation: ScenePreparation {
                cleanup: ScenePreparationActions {
                    actions: vec![TestActionType::CleanTmpFolder],
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let calc = CalculatedScenario::from_scenario(&scenario, None);
        assert!(
            calc.tasks.is_empty(),
            "cleanup must be skipped when scenes list is empty"
        );
    }

    const EXPECT_YAML: &str = r#"
name: expect
description: t
variables:
  version: "1.0"
  linux:
    flavor: deb
parameters: {}
actions:
  - name: E
    action: HttpResponse
    parameters:
      script: 'body.contains("${version}") && x == "${unknown}" && "${flavor}" != ""'
files: []
scene_preparation: {}
scenes:
  - name: s
    execution:
      os: Linux
    phases:
      - E
laboratories:
  - id: lab
    variables:
      version: "9.9"
"#;

    fn expect_script(calc: &CalculatedScenario) -> String {
        calc.tasks[0]
            .parameters
            .get("script")
            .unwrap()
            .try_into()
            .unwrap()
    }

    #[test]
    fn server_expectations_expand_variables_and_keep_unknown_names() {
        let s: TestScenario = serde_yaml::from_str(EXPECT_YAML).unwrap();
        let calc = CalculatedScenario::from_scenario(&s, None);
        assert_eq!(
            expect_script(&calc),
            r#"body.contains("1.0") && x == "${unknown}" && "deb" != """#
        );
    }

    #[test]
    fn a_lab_variable_beats_the_scenario_one_in_server_expectations() {
        let s: TestScenario = serde_yaml::from_str(EXPECT_YAML).unwrap();
        let calc = CalculatedScenario::from_scenario(&s, s.get_laboratory("lab"));
        assert!(expect_script(&calc).starts_with(r#"body.contains("9.9")"#));
    }

    #[test]
    fn should_build_calculated_scenario_without_lab() {
        let scenario = TestScenario {
            name: "no-lab".to_string(),
            scenes: vec![TestScene {
                name: "scene-1".to_string(),
                phases: vec![TestActionType::Install.into()],
                phase_timeout: Duration::from_secs(5),
                ..Default::default()
            }],
            ..Default::default()
        };
        let calc = CalculatedScenario::from(&scenario);
        assert_eq!(calc.lab_id, None);
        assert!(calc.lab.is_none());
        assert_eq!(calc.tasks.len(), 1);
    }

    #[test]
    fn should_build_calculated_scenario_with_lab() {
        use std::collections::BTreeMap;
        let scenario = TestScenario {
            name: "with-lab".to_string(),
            scenes: vec![TestScene {
                name: "scene-1".to_string(),
                phases: vec![
                    TestActionType::Install.into(),
                    TestActionType::Uninstall.into(),
                ],
                phase_timeout: Duration::from_secs(5),
                ..Default::default()
            }],
            ..Default::default()
        };
        let lab = LaboratoryConfig {
            id: "test-lab".to_string(),
            description: "Test lab".to_string(),
            files: BTreeMap::from([("installer".to_string(), "app.exe".to_string())]),
            ..Default::default()
        };
        let calc = CalculatedScenario::from_scenario(&scenario, Some(&lab));
        assert_eq!(calc.lab_id, Some("test-lab".to_string()));
        assert!(calc.lab.is_some());
        assert_eq!(calc.lab.as_ref().unwrap().id, "test-lab");
        assert_eq!(calc.tasks.len(), 2);
    }

    #[test]
    fn should_tag_generated_tasks_with_phase_identity() {
        let scenario = TestScenario {
            scenes: vec![TestScene {
                name: "scene-1".to_string(),
                phases: vec![
                    TestActionType::Install.into(),
                    TestActionType::Uninstall.into(),
                ],
                phase_timeout: Duration::from_secs(5),
                ..Default::default()
            }],
            scene_preparation: ScenePreparation {
                before: ScenePreparationActions {
                    actions: vec![TestActionType::CleanTmpFolder],
                },
                before_phase: ScenePreparationActions {
                    actions: vec![TestActionType::Wait],
                },
                after_phase: ScenePreparationActions {
                    actions: vec![TestActionType::UploadArtifact],
                },
                after: ScenePreparationActions {
                    actions: vec![TestActionType::CleanAppFolder],
                },
                cleanup: ScenePreparationActions {
                    actions: vec![TestActionType::ResetAppEnvVars],
                },
                ..Default::default()
            },
            ..Default::default()
        };

        let calculated = CalculatedScenario::from(&scenario);
        let phase_indexes: Vec<u32> = calculated
            .tasks
            .iter()
            .map(|task| task.phase_index)
            .collect();

        assert_eq!(
            phase_indexes,
            vec![
                NO_PHASE_INDEX,
                0,
                0,
                0,
                1,
                1,
                1,
                NO_PHASE_INDEX,
                NO_PHASE_INDEX,
            ]
        );
    }
}

#[cfg(test)]
mod retain_installs_tests {
    use super::*;

    fn tasks_for(yaml: &str) -> Vec<moxidize_core::tasks::AgentTask> {
        let scenario: TestScenario = serde_yaml::from_str(yaml).unwrap();
        CalculatedScenario::from(&scenario).tasks
    }

    const SCENES: &str = r#"
name: r
description: t
variables: {}
parameters: {}
actions: []
scene_preparation:
  before:
    actions: [Wait]
scenes:
  - name: inherits
    phases: [Wait]
  - name: keeps
    execution:
      retain_installs: true
    phases: [Wait]
  - name: drops
    execution:
      retain_installs: false
    phases: [Wait]
"#;

    fn flags(tasks: &[moxidize_core::tasks::AgentTask]) -> Vec<(u32, bool)> {
        let mut out: Vec<(u32, bool)> = tasks
            .iter()
            .filter(|t| t.phase_index != NO_PHASE_INDEX)
            .map(|t| (t.scene_id, t.retain_installs))
            .collect();
        out.dedup();
        out
    }

    #[test]
    fn default_is_not_retained() {
        let tasks = tasks_for(SCENES);
        assert_eq!(flags(&tasks), [(0, false), (1, true), (2, false)]);
    }

    #[test]
    fn scenario_level_flag_reaches_phase_and_preparation_tasks() {
        let tasks = tasks_for(&format!("retain_installs: true\n{SCENES}"));
        assert_eq!(flags(&tasks), [(0, true), (1, true), (2, false)]);
        assert!(
            tasks.iter().any(|t| t.preparation && t.retain_installs),
            "scene_preparation tasks carry the flag too"
        );
    }
}

#[cfg(test)]
mod missing_files_tests {
    use super::*;

    fn scenario() -> (TestScenario, ScenarioParameters) {
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: f
description: t
variables: {}
parameters:
  windows:
    $installer: MyApp.msi
  linux:
    $installer: myapp.deb
files: [MyApp.msi, myapp.deb]
actions: []
scene_preparation: {}
scenes: []
"#,
        )
        .unwrap();
        let params = scenario.parameters.clone();
        (scenario, params)
    }

    #[test]
    fn a_file_produced_by_the_scenario_own_build_is_not_required_beforehand() {
        let (mut s, p) = scenario();
        s.builds.push(moxidize_core::scenario::BuildConfig {
            name: "b".into(),
            output_artifact: "MyApp.msi".into(),
            ..Default::default()
        });
        let msgs = missing_files(
            &s,
            &p,
            &s.variables,
            &Default::default(),
            &[Os::Windows],
            |_| false,
        );
        assert!(msgs.is_empty(), "{msgs:?}");
    }

    #[test]
    fn only_the_files_of_connected_operating_systems_are_required() {
        let (s, p) = scenario();
        let none = Default::default();
        let msgs = missing_files(&s, &p, &s.variables, &none, &[Os::Windows], |_| false);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(msgs[0].contains("MyApp.msi") && msgs[0].contains("Windows"));
        assert_eq!(
            missing_files(
                &s,
                &p,
                &s.variables,
                &none,
                &[Os::Windows, Os::Linux],
                |_| false
            )
            .len(),
            2
        );
        assert!(
            missing_files(&s, &p, &s.variables, &none, &[Os::Windows], |n| n
                == "MyApp.msi")
            .is_empty()
        );
        assert!(missing_files(&s, &p, &s.variables, &none, &[], |_| false).is_empty());
    }

    #[test]
    fn every_task_of_a_fresh_scene_carries_the_flag() {
        let yaml = r#"
name: fresh
description: t
variables: {}
parameters: {}
actions: []
files: []
machine_profiles:
  every:
    strategy: broadcast
    environments:
      - os: Windows
scene_preparation:
  before: {actions: [Wait]}
  after_first: {actions: [Wait]}
  after: {actions: [Wait]}
  cleanup: {actions: [CleanTmpFolder]}
scenes:
  - name: plain
    phases: [Wait]
  - name: fresh
    execution:
      requires_fresh_machine: true
    phases: [Wait, Wait]
"#;
        let mut s: TestScenario = serde_yaml::from_str(yaml).unwrap();
        let calc = CalculatedScenario::from_scenario(&s, None);
        for t in &calc.tasks {
            assert_eq!(
                t.requires_fresh_machine,
                t.scene_id == 1,
                "task {} ({:?}, scene {}, preparation {})",
                t.id,
                t.action,
                t.scene_id,
                t.preparation
            );
        }
        // A last scene spread over several machines: cleanup goes to any agent.
        s.scenes[1].execution.targets = Some(
            moxidize_core::scenario::SceneMachineTargets::Profile("every".into()),
        );
        let calc = CalculatedScenario::from_scenario(&s, None);
        let cleanup: Vec<_> = calc
            .tasks
            .iter()
            .filter(|t| t.action == TestActionType::CleanTmpFolder)
            .collect();
        assert_eq!(cleanup.len(), 1);
        assert!(!cleanup[0].requires_fresh_machine);
        assert!(calc
            .tasks
            .iter()
            .filter(|t| t.scene_id == 1 && t.action == TestActionType::Wait)
            .all(|t| t.requires_fresh_machine));
    }
}

#[cfg(test)]
mod lab_slot_tests {
    use super::*;
    use moxidize_core::scenario::LaboratoryAgentSlot;

    #[test]
    fn lab_slots_are_the_agent_slots_of_the_lab_and_none_without_one() {
        let mut calculated = CalculatedScenario::default();
        assert!(calculated.lab_slots().is_empty());
        calculated.lab = Some(LaboratoryConfig {
            id: "staging".into(),
            description: String::new(),
            overrides: Default::default(),
            variables: Default::default(),
            files: Default::default(),
            agents: vec![LaboratoryAgentSlot {
                tags: vec!["db".into()],
                ..Default::default()
            }],
        });
        let slots = calculated.lab_slots();
        assert_eq!(slots.len(), 1);
        assert_eq!(slots[0].tags, vec!["db".to_string()]);
        let run = crate::repository::memory::ActiveRun {
            scenario: calculated,
            ..Default::default()
        };
        assert_eq!(run.lab_slots().len(), 1);
    }
}

#[cfg(test)]
mod machine_variant_tests {
    use super::*;

    const SCENARIO: &str = r#"
name: flavors
description: t
variables:
  installer: ""
parameters:
  linux:
    $installer: "${installer}"
actions: []
files:
  - "${installer}"
  - lab-ca.crt
scene_preparation: {}
machine_profiles:
  pool:
    strategy: broadcast
    environments:
      - os: Linux
        hostname: [el8-a, el8-b]
        variables:
          installer: "app-el8.rpm"
      - os: Linux
        hostname: deb-a
        variables:
          installer: "app-bookworm.deb"
      - os: Windows
scenes:
  - name: s
    execution:
      targets: pool
    phases: [Wait]
"#;

    fn scenario() -> TestScenario {
        serde_yaml::from_str(SCENARIO).unwrap()
    }

    #[test]
    fn only_environments_with_variables_are_variants_and_are_named_by_hostname() {
        let variants = machine_variants(&scenario());
        let labels: Vec<_> = variants.iter().map(|v| v.label.as_str()).collect();
        assert_eq!(labels, ["el8-a, el8-b", "deb-a"]);
        assert_eq!(variants[0].values["installer"], "app-el8.rpm");
    }

    #[test]
    fn each_variants_own_installer_must_be_in_the_store_and_the_message_names_the_machines() {
        let s = scenario();
        let merged = s.merge_parameters_with_lab(None);
        let vars = s.merge_variables_with_lab(None);
        let none = std::collections::BTreeMap::new();
        let have = ["app-el8.rpm", "lab-ca.crt"];
        let msgs = missing_machine_files(&s, &merged, &vars, &none, |n| have.contains(&n));
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert!(
            msgs[0].contains("app-bookworm.deb") && msgs[0].contains("deb-a"),
            "{msgs:?}"
        );
        let all = ["app-el8.rpm", "app-bookworm.deb", "lab-ca.crt"];
        assert!(missing_machine_files(&s, &merged, &vars, &none, |n| all.contains(&n)).is_empty());
    }

    #[test]
    fn an_empty_run_wide_installer_is_not_a_missing_file() {
        let s = scenario();
        let merged = s.merge_parameters_with_lab(None);
        let vars = s.merge_variables_with_lab(None);
        let none = std::collections::BTreeMap::new();
        let msgs = missing_files(&s, &merged, &vars, &none, &[Os::Linux], |_| false);
        assert!(msgs.is_empty(), "{msgs:?}");
    }

    #[test]
    fn a_scenario_without_machine_variables_has_nothing_extra_to_check() {
        let mut s = scenario();
        for spec in s.machine_profiles.values_mut() {
            for e in &mut spec.environments {
                e.variables.clear();
            }
        }
        let none = std::collections::BTreeMap::new();
        let merged = s.merge_parameters_with_lab(None);
        let vars = s.merge_variables_with_lab(None);
        assert!(missing_machine_files(&s, &merged, &vars, &none, |_| false).is_empty());
    }
}
