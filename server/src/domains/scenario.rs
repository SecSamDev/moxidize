use std::collections::BTreeMap;

use moxidize_core::{action::TestActionType, api::agent::AgentRole, parameters::{TestParameters, REMOTE_SERVER}, scenario::{LaboratoryConfig, SceneExecutionStrategy, ScenePreparationActions, TestScenario, TestScene}, tasks::{AgentTask, NO_PHASE_INDEX}};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CalculatedScenario {
    pub name : String,
    pub remote_server : Option<String>,
    pub scenes : BTreeMap<u32, String>,
    pub tasks : Vec<AgentTask>,
    pub scenario : TestScenario,
    #[serde(default)]
    pub lab_id: Option<String>,
    #[serde(default)]
    pub lab: Option<LaboratoryConfig>,
}

impl CalculatedScenario {
    pub fn from_scenario(scenario: &TestScenario, lab: Option<&LaboratoryConfig>) -> Self {
        let remote_server : Option<String> = match scenario.parameters.global.get(REMOTE_SERVER) {
            Some(v) =>  Some(v.try_into().unwrap_or_default()),
            None => None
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
        for action in &scenario.scene_preparation.cleanup.actions {
            tasks.push(AgentTask {
                scene_id : scenario.scenes.len() as u32 - 1,
                phase_index : NO_PHASE_INDEX,
                run_id : String::new(),
                action : action.clone(),
                agent : String::new(),
                id : tasks.len() as u32,
                preparation : true,
                required_role : AgentRole::RunExecutor,
                required_os : None,
                required_agent_id : None,
                binding_key : format!("scene:{}", scenario.scenes.len() as u32 - 1),
                execution_strategy : SceneExecutionStrategy::Singleton,
                target_environments : Vec::new(),
                requires_fresh_machine : false,
                limit : scenario.scene_preparation.phase_timeout.as_millis() as i64,
                parameters : TestParameters::new()
            })
        }
        Self {
            scenes,
            scenario : scenario.clone(),
            name : scenario.name.to_string(),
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

fn scene_to_tasks(scene : &TestScene, scene_i : u32, scenario : &TestScenario, tasks : &mut Vec<AgentTask>) {
    let mut i = 0;
    scene_preparation(&scenario.scene_preparation.before, scene_i, NO_PHASE_INDEX, scene, scenario, tasks);
    for phase in &scene.phases {
        scene_preparation(&scenario.scene_preparation.before_phase, scene_i, i, scene, scenario, tasks);
        if i == scene.phases.len() as u32 - 1 {
            scene_preparation(&scenario.scene_preparation.before_last, scene_i, i, scene, scenario, tasks);
        }
        phase_to_tasks(phase, scene_i, i, scene, scenario, tasks);
        if i == 0 {
            scene_preparation(&scenario.scene_preparation.after_first, scene_i, i, scene, scenario, tasks);
        }
        scene_preparation(&scenario.scene_preparation.after_phase, scene_i, i, scene, scenario, tasks);
        i += 1;
    }
    scene_preparation(&scenario.scene_preparation.after, scene_i, NO_PHASE_INDEX, scene, scenario, tasks);
}
fn phase_to_tasks(phase : &TestActionType, scene_id : u32, phase_index : u32, scene : &TestScene, _scenario : &TestScenario, tasks : &mut Vec<AgentTask>) {
    let scene_targets = _scenario.resolve_scene_machine_targets(scene);
    let execution_strategy = scene_targets.as_ref().map(|targets| targets.effective_strategy()).unwrap_or_default();
    let target_environments = scene_targets.clone().map(|targets| targets.environments).unwrap_or_default();
    let required_os = scene_targets.as_ref().and_then(|targets| targets.common_required_os()).or_else(|| scene.execution.os.clone());
    tasks.push(AgentTask {
        scene_id,
        phase_index,
        run_id : String::new(),
        action : phase.clone(),
        agent : String::new(),
        id : tasks.len() as u32,
        preparation : false,
        required_role : AgentRole::RunExecutor,
        required_os,
        required_agent_id : None,
        binding_key : format!("scene:{scene_id}"),
        execution_strategy,
        target_environments,
        requires_fresh_machine : scene.execution.requires_fresh_machine,
        limit : scene.phase_timeout.as_millis() as i64,
        parameters : TestParameters::new()
    });
}

fn scene_preparation(preps : &ScenePreparationActions, scene_id : u32, phase_index : u32, scene : &TestScene, _scenario : &TestScenario, tasks : &mut Vec<AgentTask>) {
    let scene_targets = _scenario.resolve_scene_machine_targets(scene);
    let execution_strategy = scene_targets.as_ref().map(|targets| targets.effective_strategy()).unwrap_or_default();
    let target_environments = scene_targets.clone().map(|targets| targets.environments).unwrap_or_default();
    let required_os = scene_targets.as_ref().and_then(|targets| targets.common_required_os()).or_else(|| scene.execution.os.clone());
    for action in &preps.actions {
        tasks.push(AgentTask {
            scene_id,
            phase_index,
            run_id : String::new(),
            action : action.clone(),
            agent : String::new(),
            id : tasks.len() as u32,
            preparation : true,
            required_role : AgentRole::RunExecutor,
            required_os : required_os.clone(),
            required_agent_id : None,
            binding_key : format!("scene:{scene_id}"),
            execution_strategy : execution_strategy.clone(),
            target_environments : target_environments.clone(),
            requires_fresh_machine : false,
            limit : scene.phase_timeout.as_millis() as i64,
            parameters : TestParameters::new()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use moxidize_core::{action::TestActionType, scenario::{ScenePreparation, ScenePreparationActions, TestScenario, TestScene}, tasks::NO_PHASE_INDEX};

    use super::CalculatedScenario;

    #[test]
    fn should_tag_generated_tasks_with_phase_identity() {
        let scenario = TestScenario {
            scenes: vec![TestScene {
                name: "scene-1".to_string(),
                phases: vec![TestActionType::Install, TestActionType::Uninstall],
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
        let phase_indexes: Vec<u32> = calculated.tasks.iter().map(|task| task.phase_index).collect();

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