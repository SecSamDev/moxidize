use std::collections::BTreeMap;

use moxidize_core::{
    action::TestActionType,
    api::agent::AgentRole,
    err::{MoxidizeError, MoxidizeResult},
    parameters::{ScenarioParameters, TestParameters, REMOTE_SERVER},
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
}

fn warn_unknown_custom_actions(scenario: &TestScenario) {
    let known: std::collections::BTreeSet<&str> =
        scenario.actions.iter().map(|a| a.name.as_str()).collect();
    let check = |action: &TestActionType| {
        if let TestActionType::Custom(name) = action {
            if !known.contains(name.as_str()) {
                log::warn!(
                    "Scenario '{}': unknown custom action '{}' — will fail at agent execution time",
                    scenario.name,
                    name
                );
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
}

/// Returns the required parameter keys for a built-in action type.
fn required_params_for(action: &TestActionType) -> &'static [&'static str] {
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

/// Validates that required parameters for all built-in actions in a scenario are present
/// in the merged parameter set (scenario + lab). Returns `InvalidInput` with all missing
/// parameters listed if any are absent.
pub fn validate_scenario(
    scenario: &TestScenario,
    params: &ScenarioParameters,
) -> MoxidizeResult<()> {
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

impl CalculatedScenario {
    pub fn from_scenario(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> Self {
        warn_unknown_custom_actions(scenario);
        let remote_server: Option<String> = match scenario.parameters.global.get(REMOTE_SERVER) {
            Some(v) => Some(v.try_into().unwrap_or_default()),
            None => None,
        };
        let lab_id = lab.map(|l| l.id.clone());
        let mut tasks = Vec::with_capacity(scenario.scenes.len() * 32);
        let mut scenes = BTreeMap::new();
        let mut i = 0;
        for scene in &scenario.scenes {
            scenes.insert(i, scene.name.clone());
            scene_to_tasks(scene, i, scenario, &mut tasks);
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
                    execution_strategy: SceneExecutionStrategy::Singleton,
                    target_environments: Vec::new(),
                    requires_fresh_machine: false,
                    critical: false,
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
        }
    }
}

impl From<&TestScenario> for CalculatedScenario {
    fn from(test: &TestScenario) -> Self {
        Self::from_scenario(test, None)
    }
}

fn scene_to_tasks(
    scene: &TestScene,
    scene_i: u32,
    scenario: &TestScenario,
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
        tasks,
    );
    for phase in &scene.phases {
        scene_preparation(
            &scenario.scene_preparation.before_phase,
            scene_i,
            i,
            scene,
            scenario,
            tasks,
        );
        if i == scene.phases.len() as u32 - 1 {
            scene_preparation(
                &scenario.scene_preparation.before_last,
                scene_i,
                i,
                scene,
                scenario,
                tasks,
            );
        }
        phase_to_tasks(phase, scene_i, i, scene, scenario, tasks);
        if i == 0 {
            scene_preparation(
                &scenario.scene_preparation.after_first,
                scene_i,
                i,
                scene,
                scenario,
                tasks,
            );
        }
        scene_preparation(
            &scenario.scene_preparation.after_phase,
            scene_i,
            i,
            scene,
            scenario,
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
        tasks,
    );
}
fn phase_to_tasks(
    phase: &TestPhase,
    scene_id: u32,
    phase_index: u32,
    scene: &TestScene,
    _scenario: &TestScenario,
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
    tasks.push(AgentTask {
        scene_id,
        phase_index,
        run_id: String::new(),
        trace_id: String::new(),
        action: phase.action().clone(),
        agent: String::new(),
        id: tasks.len() as u32,
        preparation: false,
        required_role: AgentRole::RunExecutor,
        required_os,
        required_agent_id: None,
        binding_key: format!("scene:{scene_id}"),
        execution_strategy,
        target_environments,
        requires_fresh_machine: scene.execution.requires_fresh_machine,
        critical: phase.is_critical(),
        limit: scene.phase_timeout.as_millis() as i64,
        parameters: TestParameters::new(),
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
        tasks.push(AgentTask {
            scene_id,
            phase_index,
            run_id: String::new(),
            trace_id: String::new(),
            action: action.clone(),
            agent: String::new(),
            id: tasks.len() as u32,
            preparation: true,
            required_role: AgentRole::RunExecutor,
            required_os: required_os.clone(),
            required_agent_id: None,
            binding_key: format!("scene:{scene_id}"),
            execution_strategy: execution_strategy.clone(),
            target_environments: target_environments.clone(),
            requires_fresh_machine: false,
            critical: false,
            limit: scene.phase_timeout.as_millis() as i64,
            parameters: TestParameters::new(),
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
