use std::collections::BTreeSet;

use moxidize_core::{
    api::agent::SoftwareVersion,
    scenario::EnvironmentSelector,
};

use crate::{
    repository::memory::{Database, QueuedTriggeredRun, TriggeredScenarioExecution},
    utils::now_milliseconds,
};

use super::matching::{build_calculated_scenario, is_server_action};

pub(super) fn wildcard_match(value: &str, pattern: &str) -> bool {
    let h = value.as_bytes();
    let p = pattern.as_bytes();
    let mut hi = 0;
    let mut pi = 0;
    let mut star_pi: Option<usize> = None;
    let mut match_hi = 0;

    while hi < h.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&h[hi])) {
            hi += 1;
            pi += 1;
            continue;
        }
        if pi < p.len() && p[pi] == b'*' {
            star_pi = Some(pi);
            match_hi = hi;
            pi += 1;
            continue;
        }
        if let Some(star) = star_pi {
            pi = star + 1;
            match_hi += 1;
            hi = match_hi;
            continue;
        }
        return false;
    }

    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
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

pub(super) fn maybe_activate_next_triggered_scenario(db: &mut Database) {
    if db.pending_trigger_runs.is_empty() {
        return;
    }
    let next = db.pending_trigger_runs.remove(0);
    let scenario = match db.scenarios.get(&next.scenario) {
        Some(v) => v.clone(),
        None => {
            log::error!(
                "Triggered run for scenario '{}' cannot start: scenario not found (removed by hot-reload?). Re-queuing.",
                next.scenario
            );
            db.pending_trigger_runs.insert(0, next);
            return;
        }
    };
    let mut calculated = build_calculated_scenario(&scenario, &db.agents, None);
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
    }
    let run_id = if next.run_id.is_empty() {
        format!("trigger-{}", now_milliseconds())
    } else {
        next.run_id.clone()
    };
    let active_trigger = next;
    db.runs.insert(
        run_id.clone(),
        crate::repository::memory::ActiveRun {
            run_id: run_id.clone(),
            trace_id: crate::utils::generate_trace_id(),
            scenario: calculated,
            active_trigger_run: Some(active_trigger),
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
                        .any(|pattern| wildcard_match(&version.version, pattern.trim()))
                {
                    continue;
                }

                let mut resolved_envs: Vec<EnvironmentSelector> = Vec::new();
                for rule in &trigger.environment_matrix {
                    if wildcard_match(&version.version, rule.version_pattern.trim()) {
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
