//! Values an action saved during a run (`HttpCall` `capture`), visible to every later task of
//! that run: they are laid over the run's variables when a task is dispatched and when a
//! server-evaluated expectation is checked.
//!
//! Secret values are kept as they are (later requests need them) but never shown: reports,
//! listings and the archived `run.json` only get a fingerprint.

use std::collections::BTreeMap;

use moxidize_core::tasks::TaskOutput;
use serde::{Deserialize, Serialize};

use crate::repository::memory::ActiveRun;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedVar {
    pub value: String,
    #[serde(default)]
    pub secret: bool,
    /// The agent whose task saved it.
    #[serde(default)]
    pub agent: String,
    pub task_id: u32,
}

/// Records what a finished task saved. A later task saving the same name replaces the value;
/// with several machines saving one name the last result wins (the plan's documented caveat).
pub fn store(
    run: &mut ActiveRun,
    outputs: BTreeMap<String, TaskOutput>,
    agent: &str,
    task_id: u32,
) {
    for (name, out) in outputs {
        if let Some(old) = run.variables.get(&name) {
            if old.value != out.value && old.agent != agent {
                log::warn!(
                    "Run {}: '{}' was saved by '{}' and is now replaced by the value from '{}'",
                    run.run_id,
                    name,
                    old.agent,
                    agent
                );
            }
        }
        let var = CapturedVar {
            value: out.value,
            secret: out.secret,
            agent: agent.to_string(),
            task_id,
        };
        run.agent_variables
            .entry(agent.to_string())
            .or_default()
            .insert(name.clone(), var.clone());
        run.variables.insert(name, var);
    }
}

/// Names and values as text, for expansion, as `agent` sees them: the run-wide values (the
/// last saved) with that agent's own on top. `None` gives the run-wide ones only.
pub fn text_values(run: &ActiveRun, agent: Option<&str>) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = run
        .variables
        .iter()
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect();
    if let Some(own) = agent.and_then(|a| run.agent_variables.get(a)) {
        out.extend(own.iter().map(|(k, v)| (k.clone(), v.value.clone())));
    }
    out
}

/// The values that must never be shown.
pub fn secret_values(run: &ActiveRun) -> Vec<String> {
    let mut out: Vec<String> = run
        .variables
        .values()
        .chain(run.agent_variables.values().flat_map(|m| m.values()))
        .filter(|v| v.secret)
        .map(|v| v.value.clone())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Names of the variables a run's scenario saves: the `capture` keys of its `HttpCall` custom
/// actions.
pub fn declared_names(scenario: &moxidize_core::scenario::TestScenario) -> Vec<String> {
    moxidize_core::scenario_check::captured_names(scenario)
}

/// Saved names that a scenario, laboratory, profile or `--var` value or a built-in already
/// defines: which of the two a `${name}` meant would depend on timing, so the run is refused.
pub fn collisions(
    scenario: &moxidize_core::scenario::TestScenario,
    lab: Option<&moxidize_core::scenario::LaboratoryConfig>,
) -> Vec<String> {
    let vars = scenario.merge_variables_with_lab(lab);
    let defined = |name: &str| {
        [
            moxidize_core::variables::ARCH_VAR,
            moxidize_core::variables::OS_VAR,
            moxidize_core::variables::HOSTNAME_VAR,
        ]
        .contains(&name)
            || vars.global.0.contains_key(name)
            || vars.windows.0.contains_key(name)
            || vars.linux.0.contains_key(name)
    };
    declared_names(scenario)
        .into_iter()
        .filter(|n| defined(n))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(v: &str, secret: bool) -> TaskOutput {
        TaskOutput {
            value: v.into(),
            secret,
        }
    }

    #[test]
    fn stores_replaces_and_separates_secrets() {
        let mut run = ActiveRun::default();
        store(
            &mut run,
            BTreeMap::from([
                ("id".into(), out("1", false)),
                ("tok".into(), out("s3cret-value", true)),
            ]),
            "a",
            3,
        );
        store(
            &mut run,
            BTreeMap::from([("id".into(), out("2", false))]),
            "a",
            4,
        );
        assert_eq!(text_values(&run, None)["id"], "2");
        assert_eq!(run.variables["id"].task_id, 4);
        assert_eq!(secret_values(&run), vec!["s3cret-value".to_string()]);
    }
}
