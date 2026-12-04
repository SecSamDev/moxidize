use std::collections::BTreeSet;

use moxidize_core::{
    api::agent::SoftwareVersion,
    parameters::TestParameter,
    scenario::{EnvironmentSelector, SceneMachineEnvironment},
    tasks::AgentTask,
};

use crate::{
    repository::memory::{Database, QueuedTriggeredRun, TriggeredScenarioExecution},
    utils::now_milliseconds,
};

use super::{
    lifecycle::unique_run_id,
    matching::{build_calculated_scenario, hostname_matches_pattern, is_server_action},
};

/// Makes every machine the task may run on carry all of `tags`, keeping whatever
/// environments the scenario already restricts it to.
fn require_tags(task: &mut AgentTask, tags: &[String]) {
    if task.target_environments.is_empty() {
        task.target_environments
            .push(SceneMachineEnvironment::default());
    }
    for environment in &mut task.target_environments {
        for tag in tags {
            if !environment
                .tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(tag))
            {
                environment.tags.push(tag.clone());
            }
        }
    }
}

fn is_within_trigger_cooldown(
    db: &Database,
    scenario: &str,
    software: &str,
    version: &str,
    environment: &str,
    cooldown_ms: i64,
) -> bool {
    if cooldown_ms <= 0 {
        return false;
    }
    let now = now_milliseconds();
    db.triggered_scenarios.iter().rev().any(|entry| {
        entry.scenario == scenario
            && entry.software == software
            && entry.version == version
            && entry
                .environments
                .iter()
                .any(|env| env.trim().eq_ignore_ascii_case(environment))
            && now.saturating_sub(entry.triggered_at) < cooldown_ms
    })
}

fn default_environment() -> EnvironmentSelector {
    EnvironmentSelector {
        name: "default".to_string(),
        os: None,
        role: None,
        tags: Vec::new(),
    }
}

pub(super) fn enqueue_trigger_run_if_new(db: &mut Database, mut run: QueuedTriggeredRun) {
    run.scenario = run.scenario.trim().to_string();
    run.software = run.software.trim().to_ascii_lowercase();
    run.version = run.version.trim().to_string();
    run.environment = run.environment.trim().to_ascii_lowercase();
    run.required_tags = run
        .required_tags
        .into_iter()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .collect();
    if run.scenario.is_empty()
        || run.software.is_empty()
        || run.version.is_empty()
        || run.environment.is_empty()
    {
        return;
    }
    if db.pending_trigger_runs.iter().any(|v| {
        v.scenario == run.scenario
            && v.software == run.software
            && v.version == run.version
            && v.environment == run.environment
    }) {
        return;
    }
    if db.runs.values().any(|active_run| {
        active_run.active_trigger_run.as_ref().is_some_and(|t| {
            t.scenario == run.scenario
                && t.software == run.software
                && t.version == run.version
                && t.environment == run.environment
        })
    }) {
        return;
    }
    db.pending_trigger_runs.push(run);
}

pub(super) fn maybe_activate_next_triggered_scenario(
    db: &mut Database,
    log_dir: Option<&std::path::Path>,
    profiles: &moxidize_core::profile::ProfileSet,
    pool: Option<&crate::services::vm_pool::PoolConfig>,
) {
    if db.pending_trigger_runs.is_empty() {
        return;
    }
    let next = db.pending_trigger_runs.remove(0);
    let scenario = match db.scenarios.get(&next.scenario) {
        Some(v) => v.clone(),
        None => {
            log::error!(
                "Triggered run for scenario '{}' cannot start: scenario not found (removed by hot-reload?). Moving it to the back of the queue.",
                next.scenario
            );
            // Not back to the front: it would hold up every trigger queued behind it.
            db.pending_trigger_runs.push(next);
            return;
        }
    };
    let mut scenario = scenario;
    // Profiles first (the scenario's defaults, then the trigger's own): the detected
    // version is applied after them so it cannot be shadowed.
    let mut profile_names = scenario.default_profiles.clone();
    if let Some(t) = scenario
        .triggers
        .iter()
        .find(|t| t.software.trim().eq_ignore_ascii_case(&next.software))
    {
        profile_names.extend(t.profiles.iter().cloned());
    }
    let mut values = std::collections::BTreeMap::new();
    match profiles.resolve(&profile_names) {
        Ok(chain) => {
            moxidize_core::profile::apply_profiles(&mut scenario, None, &chain);
            for p in &chain {
                values.extend(p.text_variables());
            }
        }
        Err(e) => {
            log::error!(
                "Triggered run of '{}' ({} {}) dropped: {}",
                next.scenario,
                next.software,
                next.version,
                e
            );
            return;
        }
    }
    // The detected version reaches the scenario as parameters and as variables, so
    // actions can install or assert exactly what the trigger saw, and `${trigger_version}`
    // works inside installer names.
    let mut trigger_vars = moxidize_core::variables::ScenarioVariables::default();
    for (name, value) in [
        ("trigger_software", &next.software),
        ("trigger_version", &next.version),
        ("trigger_environment", &next.environment),
    ] {
        scenario
            .parameters
            .global
            .insert(name, TestParameter::Text(value.clone()));
        trigger_vars
            .global
            .insert(name, TestParameter::Text(value.clone()));
        values.insert(name.to_string(), value.clone());
    }
    moxidize_core::profile::apply_values(
        &mut scenario,
        None,
        &trigger_vars,
        &moxidize_core::parameters::ScenarioParameters::default(),
    );
    {
        use moxidize_core::profile::OsBuckets;
        let merged = scenario.merge_variables_with_lab(None);
        let missing: Vec<&str> = scenario
            .required_variables
            .iter()
            .filter(|n| !merged.buckets().iter().any(|b| b.contains_key(n.as_str())))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            log::error!(
                "Triggered run of '{}' dropped: no value for required variable(s) {}; name a profile in the trigger or in default_profiles",
                next.scenario,
                missing.join(", ")
            );
            return;
        }
    }
    let mut calculated = build_calculated_scenario(&scenario, db, None, pool);
    for task in calculated.tasks.iter_mut() {
        if is_server_action(&task.action) {
            continue;
        }
        if let Some(os) = next.required_os.clone() {
            task.required_os = Some(os);
        }
        if let Some(role) = next.required_role.clone() {
            task.required_role = role;
        }
        if !next.required_tags.is_empty() {
            require_tags(task, &next.required_tags);
        }
    }
    let run_id = unique_run_id(
        db,
        &if next.run_id.is_empty() {
            format!("trigger-{}", now_milliseconds())
        } else {
            next.run_id.clone()
        },
    );
    // Same bookkeeping as a manual start: without it the run never times out, its
    // server-evaluated expectations never start and its builds are never queued.
    let pending_queue: BTreeSet<(u32, u32, u32)> = calculated
        .tasks
        .iter()
        .map(|t| (t.scene_id, t.phase_index, t.id))
        .collect();
    let pending_build_names: Vec<String> = scenario.builds.iter().map(|b| b.name.clone()).collect();
    for build in &scenario.builds {
        db.pending_builds
            .push(super::ProductionService::build_task_from_config(build));
    }
    let active_trigger = next;
    db.runs.insert(
        run_id.clone(),
        crate::repository::memory::ActiveRun {
            run_id: run_id.clone(),
            trace_id: crate::utils::generate_trace_id(),
            scenario: calculated,
            active_trigger_run: Some(active_trigger),
            pending_build_names,
            profiles: profile_names,
            profile_values: crate::domains::scenario::mask_secret_values(values),
            created_at: now_milliseconds(),
            pending_queue,
            log_start: log_dir.map(super::archive::log_sizes).unwrap_or_default(),
            ..Default::default()
        },
    );
}

pub(super) fn evaluate_version_triggers(db: &mut Database, versions: &[SoftwareVersion]) {
    let now = now_milliseconds();
    let scenarios: Vec<_> = db.scenarios.values().cloned().collect();
    for scenario in &scenarios {
        for trigger in &scenario.triggers {
            let trigger_software = trigger.software.trim().to_ascii_lowercase();
            if trigger_software.is_empty() {
                continue;
            }
            for version in versions {
                if version.software != trigger_software {
                    continue;
                }
                if !trigger.version_allowlist.is_empty()
                    && !trigger
                        .version_allowlist
                        .iter()
                        .any(|pattern| hostname_matches_pattern(&version.version, pattern.trim()))
                {
                    continue;
                }

                let mut resolved_envs: Vec<EnvironmentSelector> = Vec::new();
                for rule in &trigger.environment_matrix {
                    if hostname_matches_pattern(&version.version, rule.version_pattern.trim()) {
                        for env in &rule.environments {
                            if !env.name.trim().is_empty() {
                                resolved_envs.push(env.clone());
                            }
                        }
                    }
                }

                if resolved_envs.is_empty() {
                    resolved_envs.push(default_environment());
                }

                let mut accepted_env_names: BTreeSet<String> = BTreeSet::new();
                let cooldown_ms = trigger.cooldown.as_millis() as i64;
                for env in resolved_envs {
                    let env_name = env.name.trim().to_ascii_lowercase();
                    if env_name.is_empty() {
                        continue;
                    }
                    if is_within_trigger_cooldown(
                        db,
                        &scenario.name,
                        &version.software,
                        &version.version,
                        &env_name,
                        cooldown_ms,
                    ) {
                        continue;
                    }
                    accepted_env_names.insert(env_name.clone());
                    enqueue_trigger_run_if_new(
                        db,
                        QueuedTriggeredRun {
                            scenario: scenario.name.clone(),
                            software: version.software.clone(),
                            version: version.version.clone(),
                            environment: env_name,
                            run_id: String::new(),
                            required_os: env.os.clone(),
                            required_role: env.role.clone(),
                            required_tags: env.tags.clone(),
                            queued_at: now,
                        },
                    );
                }

                if accepted_env_names.is_empty() {
                    continue;
                }

                db.triggered_scenarios.push(TriggeredScenarioExecution {
                    scenario: scenario.name.clone(),
                    software: version.software.clone(),
                    version: version.version.clone(),
                    environments: accepted_env_names.into_iter().collect(),
                    triggered_at: now,
                });
            }
        }
    }
}
