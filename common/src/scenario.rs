use std::{collections::BTreeMap, fmt, time::Duration};

use serde::{
    de::{self, MapAccess, Visitor},
    ser::SerializeMap,
    Deserialize, Deserializer, Serialize, Serializer,
};

use crate::{
    action::{CustomAction, TestActionType},
    api::agent::{AgentRole, Arch, Os},
    common::*,
    parameters::ScenarioParameters,
    variables::ScenarioVariables,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SceneExecutionStrategy {
    /// Run the task on every matching agent in parallel (one task copy per agent).
    Broadcast,
    /// Run on agents one at a time in sorted-agent-ID order. Each agent's task is only
    /// dispatched after all earlier agents' tasks for the same phase have a result.
    Iterate,
    /// Run on exactly one matching agent (first to claim the binding key).
    #[default]
    Singleton,
    /// Run on a random subset of matching agents sized to `pct`% of the
    /// matching fleet (rounded up, minimum 1 if any agent matches and `pct > 0`).
    Percentage(u8),
}

const STRATEGY_BROADCAST: &str = "broadcast";
const STRATEGY_ITERATE: &str = "iterate";
const STRATEGY_SINGLETON: &str = "singleton";
const STRATEGY_PERCENTAGE: &str = "percentage";
const STRATEGY_VARIANTS: &[&str] = &[
    STRATEGY_BROADCAST,
    STRATEGY_ITERATE,
    STRATEGY_SINGLETON,
    STRATEGY_PERCENTAGE,
];

// Manual (de)serialization rather than `#[serde(rename_all = "snake_case")]`:
// serde_yaml 0.9's derive-generated enum deserializer only accepts non-unit
// variants via a `!tag value` YAML tag, not a plain `{ percentage: 30 }`
// mapping — confirmed by a round-trip test. Unit variants keep serializing as
// the same bare lowercase strings the derive macro produced, preserving
// on-disk compatibility with existing scenario YAML.
impl Serialize for SceneExecutionStrategy {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            SceneExecutionStrategy::Broadcast => serializer.serialize_str(STRATEGY_BROADCAST),
            SceneExecutionStrategy::Iterate => serializer.serialize_str(STRATEGY_ITERATE),
            SceneExecutionStrategy::Singleton => serializer.serialize_str(STRATEGY_SINGLETON),
            SceneExecutionStrategy::Percentage(pct) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(STRATEGY_PERCENTAGE, pct)?;
                map.end()
            }
        }
    }
}

struct SceneExecutionStrategyVisitor;

impl<'de> Visitor<'de> for SceneExecutionStrategyVisitor {
    type Value = SceneExecutionStrategy;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(
            formatter,
            "\"{STRATEGY_BROADCAST}\", \"{STRATEGY_ITERATE}\", \"{STRATEGY_SINGLETON}\", or a map {{ {STRATEGY_PERCENTAGE}: <0-100> }}"
        )
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        let lower = v.to_lowercase();
        match lower.as_str() {
            STRATEGY_BROADCAST => Ok(SceneExecutionStrategy::Broadcast),
            STRATEGY_ITERATE => Ok(SceneExecutionStrategy::Iterate),
            STRATEGY_SINGLETON => Ok(SceneExecutionStrategy::Singleton),
            other => Err(de::Error::unknown_variant(other, STRATEGY_VARIANTS)),
        }
    }

    fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        self.visit_str(&v)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let key: String = map.next_key()?.ok_or_else(|| {
            de::Error::custom(format!("expected a single \"{STRATEGY_PERCENTAGE}\" key"))
        })?;
        if key != STRATEGY_PERCENTAGE {
            return Err(de::Error::unknown_field(&key, &[STRATEGY_PERCENTAGE]));
        }
        let pct: u8 = map.next_value()?;
        if pct > 100 {
            return Err(de::Error::custom(format!(
                "\"{STRATEGY_PERCENTAGE}\" must be between 0 and 100, got {pct}"
            )));
        }
        Ok(SceneExecutionStrategy::Percentage(pct))
    }
}

impl<'de> Deserialize<'de> for SceneExecutionStrategy {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(SceneExecutionStrategyVisitor)
    }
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
    /// Variables only the machines this environment matches get (text values), laid over the
    /// run's variables when their copy of a task runs: the first matching environment wins.
    /// How one scene gives each machine its own installer.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub variables: BTreeMap<String, String>,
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
        let mut iter = self
            .environments
            .iter()
            .filter_map(|environment| environment.os.clone());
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

/// A single phase in a scene — either a bare action or an extended form with flags.
///
/// YAML forms (both are valid):
/// ```yaml
/// phases:
///   - Install                         # simple: not critical
///   - action: Install
///     critical: true                  # extended: abort run on failure
/// ```
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TestPhase {
    /// Bare action type — inherits `critical: false`.
    Simple(TestActionType),
    /// Action with explicit flags.
    Extended {
        action: TestActionType,
        #[serde(default)]
        critical: bool,
        /// A failure is noted but does not fail the run (best-effort cleanup).
        #[serde(default)]
        ignore_failure: bool,
        /// Time limit of this phase, instead of the scene's `phase_timeout`.
        #[serde(
            default,
            deserialize_with = "crate::common::deserialize_opt_duration",
            serialize_with = "crate::common::serialize_opt_duration",
            skip_serializing_if = "Option::is_none"
        )]
        timeout: Option<Duration>,
    },
}

impl TestPhase {
    pub fn action(&self) -> &TestActionType {
        match self {
            Self::Simple(a) => a,
            Self::Extended { action, .. } => action,
        }
    }

    pub fn ignore_failure(&self) -> bool {
        matches!(
            self,
            Self::Extended {
                ignore_failure: true,
                ..
            }
        )
    }

    pub fn timeout(&self) -> Option<Duration> {
        match self {
            Self::Simple(_) => None,
            Self::Extended { timeout, .. } => *timeout,
        }
    }

    pub fn is_critical(&self) -> bool {
        match self {
            Self::Simple(_) => false,
            Self::Extended { critical, .. } => *critical,
        }
    }
}

impl From<TestActionType> for TestPhase {
    fn from(action: TestActionType) -> Self {
        TestPhase::Simple(action)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TestScene {
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    pub phases: Vec<TestPhase>,
    #[serde(default)]
    pub execution: SceneExecutionRequirements,
    #[serde(
        default = "default_timeout",
        deserialize_with = "deserialize_null_default"
    )]
    pub timeout: Duration,
    #[serde(
        default = "default_timeout",
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    pub phase_timeout: Duration,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VmRequirements {
    /// VM template ID to provision (must match a template known to the VmSpawner)
    pub template: String,
    #[serde(default)]
    pub min_ram_gb: u32,
    #[serde(default)]
    pub min_cpu_cores: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SceneExecutionRequirements {
    #[serde(default)]
    pub os: Option<Os>,
    #[serde(default)]
    pub requires_fresh_machine: bool,
    #[serde(default)]
    pub targets: Option<SceneMachineTargets>,
    /// When set, the server requests a VM from a VmSpawner before dispatching tasks
    #[serde(default)]
    pub vm_requirements: Option<VmRequirements>,
    /// Keep this scene's tracked installs after the scene ends (until the run
    /// ends or another run starts on the machine). Wins over the scenario value.
    #[serde(default)]
    pub retain_installs: Option<bool>,
    /// A fresh broadcast scene on a VM pool runs each machine on its own: its VM is leased when
    /// that machine can start and released when it is done, and the machine goes on to the next
    /// scene without waiting for the others. Default: true. `false` keeps every machine in
    /// lock-step (all VMs leased together, each phase waits for the slowest machine).
    #[serde(default)]
    pub per_machine: Option<bool>,
    /// With `per_machine`: at most this many of the scene's machines run at once (the rest wait
    /// for a VM to be released). Default: no limit beyond the server's `MOXIDIZE_PROXMOX_MAX_VMS`.
    #[serde(default)]
    pub max_parallel: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildConfig {
    /// Unique name used to identify and depend on this build artifact
    pub name: String,
    /// URL or path of the source archive
    pub source: String,
    /// Shell command passed to the builder agent
    pub build_command: String,
    /// Filename of the artifact produced by the build
    pub output_artifact: String,
    /// Builder agents are selected by matching these tags
    #[serde(default)]
    pub builder_tags: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TestScenario {
    /// Name of the scenario and identificator
    pub name: String,
    /// Friendly description of the scenario
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    /// Variables to auto replace text when parsing a scenario file
    pub variables: ScenarioVariables,
    /// Execution parameters
    pub parameters: ScenarioParameters,
    /// List of scenes
    pub scenes: Vec<TestScene>,
    /// Reusable scene execution profiles referenced by `execution.targets`.
    #[serde(default)]
    pub machine_profiles: BTreeMap<String, SceneMachineTargetSpec>,
    /// Custom actions with parameter overriding
    pub actions: Vec<CustomAction>,
    /// Actions to be performed for each scene
    pub scene_preparation: ScenePreparation,
    /// List of required files to be download before the testing begins
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files: Vec<String>,
    /// Optional trigger definitions used to auto-start this scenario when software versions are reported.
    #[serde(default)]
    pub triggers: Vec<VersionTrigger>,
    /// Optional laboratory configurations for parameterized testing environments.
    #[serde(default)]
    pub laboratories: Vec<LaboratoryConfig>,
    /// Build jobs that must complete before Download/Install tasks are unblocked.
    #[serde(default)]
    pub builds: Vec<BuildConfig>,
    /// Variables the run must have a value for (from a profile, `--var`, or the scenario).
    /// A run that lacks one is refused at start instead of failing on the agent.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub required_variables: Vec<String>,
    /// Profiles applied before any the run names.
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub default_profiles: Vec<String>,
    /// Keep tracked installs across scene changes; they are uninstalled when the
    /// run ends or a different run reaches the machine. A scene's
    /// `execution.retain_installs` overrides this.
    #[serde(default)]
    pub retain_installs: bool,
}

impl TestScenario {
    /// Whether the scene keeps its tracked installs once it ends.
    pub fn scene_retains_installs(&self, scene: &TestScene) -> bool {
        scene
            .execution
            .retain_installs
            .unwrap_or(self.retain_installs)
    }
}

/// Divergence status of a testing scenario relative to the file scenario it was created from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScenarioSyncStatus {
    /// Content matches the current file scenario it was cloned from.
    InSync,
    /// The file scenario it was cloned from has since changed on disk.
    Diverged,
    /// The file scenario it was cloned from no longer exists.
    BaseMissing,
    /// No base scenario is recorded (e.g. created before this tracking existed).
    NoBase,
}

/// Summary row for a file scenario, as shown in scenario listings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScenarioSummary {
    pub name: String,
    pub description: String,
    pub scene_count: usize,
    pub laboratory_count: usize,
}

/// Summary row for a testing scenario, as shown in scenario listings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TestingScenarioSummary {
    pub id: String,
    pub base: Option<String>,
    pub status: ScenarioSyncStatus,
    pub description: String,
    pub scene_count: usize,
    pub laboratory_count: usize,
}

impl From<&TestScenario> for ScenarioSummary {
    fn from(scenario: &TestScenario) -> Self {
        Self {
            name: scenario.name.clone(),
            description: scenario.description.clone(),
            scene_count: scenario.scenes.len(),
            laboratory_count: scenario.laboratories.len(),
        }
    }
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
    /// Hostname patterns (`*`/`?` globs, case-insensitive): only these machines fit the slot.
    /// Empty: any hostname. Picks the machines of one flavor when agents carry no tags.
    #[serde(default, deserialize_with = "deserialize_vec_or_single")]
    pub hostname: Vec<String>,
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
    #[serde(
        default = "default_timeout",
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    pub cooldown: Duration,
    /// Profiles applied to the runs this trigger starts, after the scenario's defaults.
    #[serde(default)]
    pub profiles: Vec<String>,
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
    #[serde(
        default = "default_timeout",
        deserialize_with = "deserialize_duration",
        serialize_with = "serialize_duration"
    )]
    pub phase_timeout: Duration,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub cleanup: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after_first: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before_last: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub before_phase: ScenePreparationActions,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub after_phase: ScenePreparationActions,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ScenePreparationActions {
    pub actions: Vec<TestActionType>,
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
            None => self.variables.clone(),
            Some(l) => {
                let mut merged = self.variables.merge_with(&l.variables);
                // Inject lab.files entries as global variables so ${key} resolves to the lab-specific file path.
                for (key, path) in &l.files {
                    if merged.global.contains_key(key) {
                        log::warn!(
                            "Lab file key '{}' overwrites an existing scenario variable",
                            key
                        );
                    }
                    merged
                        .global
                        .insert(key, crate::parameters::TestParameter::Text(path.clone()));
                }
                merged
            }
        }
    }

    pub fn resolve_scene_machine_targets(
        &self,
        scene: &TestScene,
    ) -> Option<SceneMachineTargetSpec> {
        let targets = scene.execution.targets.as_ref()?;

        match targets {
            SceneMachineTargets::Profile(name) => {
                let result = self.machine_profiles.get(name).cloned();
                if result.is_none() {
                    log::warn!(
                        "Scenario '{}': scene '{}' references unknown machine_profile '{}' — task will target any available agent",
                        self.name, scene.name, name
                    );
                }
                result
            }
            SceneMachineTargets::Override(overrides) => {
                let mut resolved = if overrides.profile.is_empty() {
                    SceneMachineTargetSpec::default()
                } else {
                    let result = self.machine_profiles.get(&overrides.profile).cloned();
                    if result.is_none() {
                        log::warn!(
                            "Scenario '{}': scene '{}' references unknown machine_profile '{}' in override — task will target any available agent",
                            self.name, scene.name, overrides.profile
                        );
                    }
                    result?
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
    fn a_phase_can_ignore_its_failure_and_set_its_own_timeout() {
        let phases: Vec<TestPhase> = serde_yaml::from_str(
            "- Install\n- { action: Cleanup, ignore_failure: true, timeout: 10m }\n- { action: Wait, critical: true }",
        )
        .unwrap();
        assert!(!phases[0].ignore_failure() && phases[0].timeout().is_none());
        assert!(phases[1].ignore_failure());
        assert_eq!(phases[1].timeout(), Some(Duration::from_secs(600)));
        assert!(phases[2].is_critical() && !phases[2].ignore_failure());
        let back: Vec<TestPhase> =
            serde_yaml::from_str(&serde_yaml::to_string(&phases).unwrap()).unwrap();
        assert_eq!(back[1].timeout(), Some(Duration::from_secs(600)));
        assert!(serde_yaml::from_str::<TestPhase>("{ action: Wait, timeout: soon }").is_err());
    }

    #[test]
    pub fn should_round_trip_percentage_execution_strategy_through_yaml() {
        let target: SceneMachineTargetSpec =
            serde_yaml::from_str("strategy:\n  percentage: 30\n").unwrap();
        assert_eq!(target.strategy, SceneExecutionStrategy::Percentage(30));

        let serialized = serde_yaml::to_string(&target).unwrap();
        let round_tripped: SceneMachineTargetSpec = serde_yaml::from_str(&serialized).unwrap();
        assert_eq!(
            round_tripped.strategy,
            SceneExecutionStrategy::Percentage(30)
        );
    }

    #[test]
    pub fn should_reject_out_of_range_percentage() {
        let result: Result<SceneMachineTargetSpec, _> =
            serde_yaml::from_str("strategy:\n  percentage: 150\n");
        assert!(result.is_err());
    }

    #[test]
    pub fn should_parse_basic_scenario() {
        let file_content = std::fs::read_to_string("./src/basic_scenario.yaml").unwrap();
        let basic_scene: TestScenario = serde_yaml::from_str(&file_content).unwrap();
        assert_eq!(
            Duration::from_secs(10),
            basic_scene.scene_preparation.phase_timeout
        );
    }

    #[test]
    pub fn should_parse_all_scenario_templates() {
        // Every scenario file under scenarios/ (including multi-file groups) must load.
        let report = crate::scenario_loader::load_scenarios(std::path::Path::new("../scenarios"));
        assert!(
            report.errors.is_empty(),
            "scenario files failed to load: {:?}",
            report.errors
        );
        assert!(
            report.scenarios.len() >= 11,
            "expected the shipped samples, found {}",
            report.scenarios.len()
        );
    }

    #[test]
    pub fn should_parse_laboratories_section() {
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: labs-test
description: test
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes: []
laboratories:
  - id: staging
    description: Staging lab
    files:
      installer: "app-staging.exe"
    agents:
      - role: RunExecutor
        os: Windows
        required: true
"#,
        )
        .unwrap();
        assert_eq!(scenario.laboratories.len(), 1);
        let lab = &scenario.laboratories[0];
        assert_eq!(lab.id, "staging");
        assert_eq!(lab.files.get("installer").unwrap(), "app-staging.exe");
        assert_eq!(lab.agents.len(), 1);
        assert!(lab.agents[0].required);
    }

    #[test]
    pub fn should_merge_lab_overrides_with_precedence() {
        use crate::parameters::TestParameter;
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: merge-test
description: test
variables:
  global_var: "base"
parameters:
  version: "1.0"
actions: []
files: []
scene_preparation: {}
scenes: []
laboratories:
  - id: lab1
    overrides:
      version: "2.0"
    variables:
      global_var: "overridden"
    files:
      installer: "app-lab.exe"
"#,
        )
        .unwrap();
        let lab = scenario.get_laboratory("lab1").unwrap();
        let merged_params = scenario.merge_parameters_with_lab(Some(lab));
        let merged_vars = scenario.merge_variables_with_lab(Some(lab));

        let version: &str = merged_params
            .global
            .get("version")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(version, "2.0");

        let global_var: &str = merged_vars
            .global
            .get("global_var")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(global_var, "overridden");

        // Lab files are injected as global variables
        let installer: &str = merged_vars
            .global
            .get("installer")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(installer, "app-lab.exe");

        // No-lab path is unchanged
        let base_params = scenario.merge_parameters_with_lab(None);
        let base_version: &str = base_params
            .global
            .get("version")
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(base_version, "1.0");
        drop(TestParameter::Null); // suppress unused import warning
    }

    #[test]
    pub fn effective_strategy_returns_singleton_when_execution_once() {
        let spec = SceneMachineTargetSpec {
            strategy: SceneExecutionStrategy::Broadcast,
            execution_once: true,
            environments: Vec::new(),
        };
        assert_eq!(spec.effective_strategy(), SceneExecutionStrategy::Singleton);
    }

    #[test]
    pub fn effective_strategy_returns_declared_when_not_execution_once() {
        let spec = SceneMachineTargetSpec {
            strategy: SceneExecutionStrategy::Iterate,
            execution_once: false,
            environments: Vec::new(),
        };
        assert_eq!(spec.effective_strategy(), SceneExecutionStrategy::Iterate);
    }

    #[test]
    pub fn common_required_os_some_when_all_same() {
        use crate::api::agent::Os;
        let spec = SceneMachineTargetSpec {
            strategy: Default::default(),
            execution_once: false,
            environments: vec![
                SceneMachineEnvironment {
                    os: Some(Os::Windows),
                    ..Default::default()
                },
                SceneMachineEnvironment {
                    os: Some(Os::Windows),
                    ..Default::default()
                },
            ],
        };
        assert_eq!(spec.common_required_os(), Some(Os::Windows));
    }

    #[test]
    pub fn common_required_os_none_when_mixed() {
        use crate::api::agent::Os;
        let spec = SceneMachineTargetSpec {
            strategy: Default::default(),
            execution_once: false,
            environments: vec![
                SceneMachineEnvironment {
                    os: Some(Os::Windows),
                    ..Default::default()
                },
                SceneMachineEnvironment {
                    os: Some(Os::Linux),
                    ..Default::default()
                },
            ],
        };
        assert!(spec.common_required_os().is_none());
    }

    #[test]
    pub fn resolve_scene_machine_targets_unknown_profile_returns_none() {
        let scenario: TestScenario = serde_yaml::from_str(
            r#"
name: Unknown
description: test
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s1
    execution:
      targets: no_such_profile
    phases: []
"#,
        )
        .unwrap();
        assert!(scenario
            .resolve_scene_machine_targets(&scenario.scenes[0])
            .is_none());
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

        let resolved = scenario
            .resolve_scene_machine_targets(&scenario.scenes[0])
            .unwrap();
        assert_eq!(
            resolved.effective_strategy(),
            SceneExecutionStrategy::Singleton
        );
        assert_eq!(resolved.environments.len(), 1);
        assert_eq!(resolved.environments[0].arch.len(), 2);
    }
}
