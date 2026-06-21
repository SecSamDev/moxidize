use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{action::{CustomAction, TestActionType}, api::agent::{AgentRole, Arch, Os}, common::*, parameters::ScenarioParameters, variables::ScenarioVariables};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SceneExecutionStrategy {
    Broadcast,
    Iterate,
    #[default]
    Singleton,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SceneMachineEnvironment {
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub versions: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub arch: Vec<Arch>,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub hostname: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub exclude_hostname: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SceneMachineTargetSpec {
    #[serde(default)]
    pub strategy: SceneExecutionStrategy,
    #[serde(default)]
    pub execution_once: bool,
    #[serde(default)]
    pub environments: Vec<SceneMachineEnvironment>,
}

impl SceneMachineTargetSpec {
    pub fn effective_strategy(&self) -> SceneExecutionStrategy {
        if self.execution_once {
            SceneExecutionStrategy::Singleton
        } else {
            self.strategy.clone()
        }
    }

    pub fn common_required_os(&self) -> Option<Os> {
        let mut iter = self.environments.iter().filter_map(|environment| environment.os.clone());
        let first = iter.next()?;
        if iter.all(|os| os == first) {
            Some(first)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SceneMachineTargetOverride {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub profile: String,
    #[serde(default)]
    pub strategy: Option<SceneExecutionStrategy>,
    #[serde(default)]
    pub execution_once: Option<bool>,
    #[serde(default)]
    pub environments: Vec<SceneMachineEnvironment>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum SceneMachineTargets {
    Profile(String),
    Override(SceneMachineTargetOverride),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
    One(T),
    Many(Vec<T>),
}

fn deserialize_vec_or_single<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    match Option::<OneOrMany<T>>::deserialize(deserializer)? {
        Some(OneOrMany::One(value)) => Ok(vec![value]),
        Some(OneOrMany::Many(values)) => Ok(values),
        None => Ok(Vec::new()),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TestScene {
    pub name : String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description : String,
    pub phases : Vec<TestActionType>,
    #[serde(default)]
    pub execution : SceneExecutionRequirements,
    #[serde(default = "default_timeout", deserialize_with = "deserialize_null_default")]
    pub timeout : Duration,
    #[serde(default = "default_timeout", deserialize_with = "deserialize_duration", serialize_with = "serialize_duration")]
    pub phase_timeout : Duration
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SceneExecutionRequirements {
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default)]
    pub requires_fresh_machine: bool,
    #[serde(default)]
    pub targets: Option<SceneMachineTargets>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TestScenario {
    /// Name of the scenario and identificator
    pub name : String,
    /// Friendly description of the scenario
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description : String,
    /// Variables to auto replace text when parsing a scenario file
    pub variables : ScenarioVariables,
    /// Execution parameters
    pub parameters : ScenarioParameters,
    /// List of scenes
    pub scenes : Vec<TestScene>,
    /// Reusable scene execution profiles referenced by `execution.targets`.
    #[serde(default)]
    pub machine_profiles: BTreeMap<String, SceneMachineTargetSpec>,
    /// Custom actions with parameter overriding
    pub actions : Vec<CustomAction>,
    /// Actions to be performed for each scene
    pub scene_preparation : ScenePreparation,
    /// List of required files to be download before the testing begins
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files : Vec<String>,
    /// Optional trigger definitions used to auto-start this scenario when software versions are reported.
    #[serde(default)]
    pub triggers: Vec<VersionTrigger>,
    /// Optional laboratory configurations for parameterized testing environments.
    #[serde(default)]
    pub laboratories: Vec<LaboratoryConfig>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LaboratoryAgentSlot {
    #[serde(default)]
    pub role: AgentRole,
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default)]
    pub arch: Option<Arch>,
    #[serde(default)]
    pub required: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LaboratoryConfig {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default)]
    pub overrides: ScenarioParameters,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub variables: ScenarioVariables,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub agents: Vec<LaboratoryAgentSlot>,
}

impl LaboratoryConfig {
    pub fn resolve_file(&self, key: &str) -> Option<&String> {
        self.files.get(key)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VersionTrigger {
    pub software: String,
    #[serde(default)]
    pub version_allowlist: Vec<String>,
    #[serde(default)]
    pub environment_matrix: Vec<VersionEnvironmentRule>,
    #[serde(default = "default_timeout", deserialize_with = "deserialize_duration", serialize_with = "serialize_duration")]
    pub cooldown: Duration,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VersionEnvironmentRule {
    pub version_pattern: String,
    #[serde(default)]
    pub environments: Vec<EnvironmentSelector>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EnvironmentSelector {
    pub name: String,
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default)]
    pub role: Option<AgentRole>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScenePreparation {
    #[serde(default = "default_timeout", deserialize_with = "deserialize_duration", serialize_with = "serialize_duration")]
    pub phase_timeout : Duration,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cleanup : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after_first : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before_last : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before_phase : ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after_phase : ScenePreparationActions
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScenePreparationActions {
    pub actions : Vec<TestActionType>
}

impl TestScenario {
    pub fn get_laboratory(&self, id: &str) -> Option<&LaboratoryConfig> {
        self.laboratories.iter().find(|l| l.id == id)
    }

    pub fn merge_parameters_with_lab(&self, lab: Option<&LaboratoryConfig>) -> ScenarioParameters {
        match lab {
            Some(l) => self.parameters.merge_with(&l.overrides),
            None => self.parameters.clone(),
        }
    }

    pub fn merge_variables_with_lab(&self, lab: Option<&LaboratoryConfig>) -> ScenarioVariables {
        match lab {
            Some(l) => self.variables.merge_with(&l.variables),
            None => self.variables.clone(),
        }
    }

    pub fn resolve_scene_machine_targets(&self, scene: &TestScene) -> Option<SceneMachineTargetSpec> {
        let targets = scene.execution.targets.as_ref()?;

        match targets {
            SceneMachineTargets::Profile(name) => self.machine_profiles.get(name).cloned(),
            SceneMachineTargets::Override(overrides) => {
                let mut resolved = if overrides.profile.is_empty() {
                    SceneMachineTargetSpec::default()
                } else {
                    self.machine_profiles.get(&overrides.profile).cloned()?
                };

                if let Some(strategy) = &overrides.strategy {
                    resolved.strategy = strategy.clone();
                }
                if let Some(execution_once) = overrides.execution_once {
                    resolved.execution_once = execution_once;
                }
                if !overrides.environments.is_empty() {
                    resolved.environments = overrides.environments.clone();
                }

                Some(resolved)
            }
        }
    }
}

#[cfg(test)]
mod tst {
    use super::*;

    #[test]
    pub fn should_parse_basic_scenario() {
        let file_content = std::fs::read_to_string("./src/basic_scenario.yaml").unwrap();
        let basic_scene : TestScenario = serde_yaml::from_str(&file_content).unwrap();
        assert_eq!(Duration::from_secs(10), basic_scene.scene_preparation.phase_timeout);
    }

    #[test]
    pub fn should_resolve_scene_target_profile_with_overrides() {
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: Targeted
description: test
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
machine_profiles:
  all_windows:
    strategy: broadcast
    environments:
      - os: Windows
        versions: ["10", "11"]
        arch: [X64, X86]
scenes:
  - name: demo
    execution:
      targets:
        profile: all_windows
        execution_once: true
    phases: []
"#,
        )
        .unwrap();

        let resolved = scenario.resolve_scene_machine_targets(&scenario.scenes[0]).unwrap();
        assert_eq!(resolved.effective_strategy(), SceneExecutionStrategy::Singleton);
        assert_eq!(resolved.environments.len(), 1);
        assert_eq!(resolved.environments[0].arch.len(), 2);
    }
}