use crate::{
    repository::memory::{Database, PendingSpawnRequest},
    utils::now_milliseconds,
};
use moxidize_core::{err::MoxidizeError, scenario::LaboratoryAgentSlot, tasks::AgentTaskResult};

use super::matching::{has_task_result, is_server_action, matches_task_requirements};

const SPAWN_TIMEOUT_MS: i64 = 120_000;
const BUILD_TIMEOUT_MS: i64 = 30 * 60 * 1_000;

pub(super) fn mark_task_failed(
    db: &mut Database,
    run_id: &str,
    task_id: u32,
    agent: &str,
    message: String,
) {
    let run = match db.runs.get(run_id) {
        Some(r) => r,
        None => return,
    };
    if has_task_result(run, task_id) {
        return;
    }
    let scenario_task = run
        .scenario
        .tasks
        .iter()
        .find(|task| task.id == task_id)
        .cloned();
    let Some(task) = scenario_task else {
        return;
    };
    let now = now_milliseconds();
    db.set_task(AgentTaskResult {
        id: task.id,
        run_id: run_id.to_string(),
        scene_id: task.scene_id,
        phase_index: task.phase_index,
        agent: agent.to_string(),
        start: now,
        end: now,
        limit: task.limit,
        action: task.action,
        parameters: task.parameters,
        result: Err(MoxidizeError::Other(message)),
    });
}

pub(super) fn evict_stale_agents(db: &mut Database) {
    const STALE_TIMEOUT_MS: i64 = 120_000;
    let now = now_milliseconds();

    let all_agent_ids: Vec<String> = db.registered_agents.keys().cloned().collect();
    let stale: Vec<String> = all_agent_ids
        .into_iter()
        .filter(|id| {
            db.agent_last_seen
                .get(id)
                .map(|&last| now - last > STALE_TIMEOUT_MS)
                .unwrap_or(false)
        })
        .collect();

    for id in stale {
        if db.agents.contains_key(&id) {
            log::info!("Evicting stale connected agent: {}", id);
            db.agents.remove(&id);
        } else {
            log::info!("Clearing grace-period reservations for disconnected agent: {}", id);
        }
        db.registered_agents.remove(&id);
        db.agent_runs.remove(&id);
        let removed_binding_suffix = format!(":agent:{id}");
        for run in db.runs.values_mut() {
            run.reserved_tasks.retain(|_, owner| owner != &id);
            run.pending_spawns.retain(|_, pending| pending.spawner_id != id);
            // Unbind singleton scene keys held by the dead agent so another agent can claim them.
            run.scene_agents.retain(|_, owner| owner != &id);
            // Clear agent-specific task requirements and binding keys tied to this agent.
            for task in run.scenario.tasks.iter_mut() {
                if task.required_agent_id.as_ref().is_some_and(|req| req == &id) {
                    task.required_agent_id = None;
                }
                if task.binding_key.ends_with(&removed_binding_suffix) {
                    task.binding_key = format!("scene:{}", task.scene_id);
                }
            }
        }
    }
}

pub(super) fn expire_pending_spawns(db: &mut Database) {
    let now = now_milliseconds();
    let run_ids: Vec<String> = db.runs.keys().cloned().collect();
    for run_id in run_ids {
        let expired: Vec<PendingSpawnRequest> = db
            .runs
            .get(&run_id)
            .map(|run| {
                run.pending_spawns
                    .values()
                    .filter(|pending| now.saturating_sub(pending.created_at) > SPAWN_TIMEOUT_MS)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for pending in expired {
            if let Some(run) = db.runs.get_mut(&run_id) {
                run.pending_spawns.remove(&pending.task_id);
                run.reserved_tasks.remove(&pending.spawn_task_id);
                run.reserved_tasks.remove(&pending.task_id);
            }
            mark_task_failed(
                db,
                &run_id,
                pending.task_id,
                &pending.spawner_id,
                format!(
                    "Timeout waiting for spawned tester for task {} (template={})",
                    pending.task_id, pending.template_id
                ),
            );
        }
    }
}

/// How long a Pending task can go without any eligible agent before it is failed.
const UNMATCHED_TASK_TIMEOUT_MS: i64 = 5 * 60 * 1_000; // 5 minutes

/// Fail tasks that have been Pending for longer than UNMATCHED_TASK_TIMEOUT_MS
/// and have no connected agent that could execute them.
pub(super) fn expire_unmatched_tasks(db: &mut Database) {
    let now = now_milliseconds();
    let run_ids: Vec<String> = db.runs.keys().cloned().collect();
    for run_id in run_ids {
        let stalled: Vec<u32> = {
            let run = match db.runs.get(&run_id) {
                Some(r) => r,
                None => continue,
            };
            if run.created_at == 0 || now.saturating_sub(run.created_at) < UNMATCHED_TASK_TIMEOUT_MS {
                continue;
            }
            let lab_slots: Vec<LaboratoryAgentSlot> = run
                .scenario
                .lab
                .as_ref()
                .map(|l| l.agents.clone())
                .unwrap_or_default();
            run.scenario
                .tasks
                .iter()
                .filter(|task| {
                    !has_task_result(run, task.id)
                        && !run.reserved_tasks.contains_key(&task.id)
                        && run.pending_spawns.get(&task.id).is_none()
                        && !is_server_action(&task.action)
                        && !db.agents.values().any(|agent| {
                            matches_task_requirements(agent, task, &lab_slots)
                        })
                })
                .map(|t| t.id)
                .collect()
        };
        for task_id in stalled {
            log::warn!(
                "Run {}: task {} has no eligible agent after {}s — timing out",
                run_id,
                task_id,
                UNMATCHED_TASK_TIMEOUT_MS / 1000
            );
            mark_task_failed(
                db,
                &run_id,
                task_id,
                "server",
                "No agent matching required OS/environment — task timed out waiting for an eligible agent".to_string(),
            );
        }
    }
}

pub(super) fn expire_pending_builds(db: &mut Database) {
    let now = now_milliseconds();
    let expired_runs: Vec<String> = db
        .runs
        .iter()
        .filter(|(_, run)| {
            !run.pending_build_names.is_empty()
                && run.created_at > 0
                && now - run.created_at > BUILD_TIMEOUT_MS
        })
        .map(|(id, _)| id.clone())
        .collect();
    for run_id in expired_runs {
        let (names, pending_task_ids) = match db.runs.get(&run_id) {
            Some(run) => {
                let names = run.pending_build_names.join(", ");
                let ids: Vec<u32> = run
                    .scenario
                    .tasks
                    .iter()
                    .filter(|t| !has_task_result(run, t.id) && !is_server_action(&t.action))
                    .map(|t| t.id)
                    .collect();
                (names, ids)
            }
            None => continue,
        };
        if let Some(run) = db.runs.get_mut(&run_id) {
            run.pending_build_names.clear();
        }
        log::error!(
            "Run {}: build(s) [{}] timed out after {}min — failing {} pending task(s)",
            run_id,
            names,
            BUILD_TIMEOUT_MS / 60_000,
            pending_task_ids.len()
        );
        for task_id in pending_task_ids {
            mark_task_failed(
                db,
                &run_id,
                task_id,
                "server",
                format!("Build timed out: [{}]", names),
            );
        }
    }
}

/// Remove completed/failed/aborted runs that have exceeded the retention window.
const COMPLETED_RUN_RETENTION_MS: i64 = 5 * 60 * 1_000;

pub(super) fn prune_completed_runs(db: &mut Database) {
    use crate::repository::memory::RunState;
    let now = now_milliseconds();
    db.runs.retain(|_, run| {
        match run.run_state {
            RunState::Completed | RunState::Failed | RunState::Aborted => {
                run.completed_at
                    .map_or(true, |t| now - t < COMPLETED_RUN_RETENTION_MS)
            }
            RunState::Running => true,
        }
    });
}
