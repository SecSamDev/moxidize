use crate::{
    repository::memory::{Database, PendingSpawnRequest, RunState, SpawnedVm},
    services::vm_pool::{lease_for, PoolConfig},
    utils::now_milliseconds,
};
use moxidize_core::{
    err::MoxidizeError,
    scenario::LaboratoryAgentSlot,
    tasks::{AgentTask, AgentTaskResult},
};

use super::matching::{
    has_task_result, is_server_action, matches_task_requirements, resolve_role_runtime_config,
};

const SPAWN_TIMEOUT_MS: i64 = 120_000;
const BUILD_TIMEOUT_MS: i64 = 30 * 60 * 1_000;

/// Scenario name the quick-run path gives its transient copy of a scenario.
pub(super) const QUICK_RUN_PREFIX: &str = "quickrun-";

/// The run id before uniqueness: `run-<scenario>-<lab>-<ms>`, or for a quick run the short
/// `qr-<UTC yyyymmdd>-<hhmmss>-<lab>` (the scenario name is the transient `quickrun-<ms>`,
/// which says nothing, and the run's display name already shows the real one).
pub(super) fn run_id_base(
    scenario: &str,
    lab: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let lab = lab.unwrap_or("default");
    if scenario.starts_with(QUICK_RUN_PREFIX) {
        format!("qr-{}-{lab}", now.format("%Y%m%d-%H%M%S"))
    } else {
        format!("run-{scenario}-{lab}-{}", now.timestamp_millis())
    }
}

/// `base` when no run has that id yet, else `base` with a `-<n>` suffix. A second-resolution
/// id (quick runs) or two starts in the same millisecond would otherwise replace a live run.
pub(super) fn unique_run_id(db: &Database, base: &str) -> String {
    unique_run_id_where(base, |id| db.runs.contains_key(id))
}

/// Like `unique_run_id`, with the ids `taken` says are in use (live runs, archived bundles).
pub(super) fn unique_run_id_where(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|candidate| !taken(candidate))
        .expect("an unbounded range yields a free id")
}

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
        outputs: Default::default(),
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

/// Unbind singleton scene keys, reservations, and task requirements held by an
/// agent so another agent can claim them and orphaned tasks get re-queued.
pub(super) fn clear_agent_run_bindings(db: &mut Database, id: &str) {
    let removed_binding_suffix = format!(":agent:{id}");
    for run in db.runs.values_mut() {
        run.reserved_tasks.retain(|_, owner| owner != id);
        run.pending_spawns
            .retain(|_, pending| pending.spawner_id != id);
        run.scene_agents.retain(|_, owner| owner != id);
        for task in run.scenario.tasks.iter_mut() {
            if task.required_agent_id.as_ref().is_some_and(|req| req == id) {
                task.required_agent_id = None;
            }
            if task.binding_key.ends_with(&removed_binding_suffix) {
                task.binding_key = format!("scene:{}", task.scene_id);
            }
        }
    }
}

/// Releases a disconnected agent's run bindings quickly so active runs don't
/// stall waiting on it. Does NOT remove the agent from `registered_agents` —
/// that roster is pruned separately, and much later, by
/// `prune_stale_registered_agents`. A VM pool's agents are offline whenever their
/// VM is stopped: their bindings (a `Broadcast` copy pinned to one of them) are the
/// pool's to manage, so they are left alone.
pub(super) fn evict_stale_agents(db: &mut Database, pool: Option<&PoolConfig>) {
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
        let pool_vm = pool.is_some_and(|cfg| {
            db.registered_agents
                .get(&id)
                .is_some_and(|a| cfg.is_pool_hostname(&a.hostname))
        });
        if pool_vm {
            if db.agents.remove(&id).is_some() {
                log::info!("Evicting stale connected agent of a pool VM: {}", id);
            }
            continue;
        }
        if db.agents.contains_key(&id) {
            log::info!("Evicting stale connected agent: {}", id);
            db.agents.remove(&id);
        } else {
            log::info!(
                "Clearing grace-period reservations for disconnected agent: {}",
                id
            );
        }
        db.agent_runs.remove(&id);
        clear_agent_run_bindings(db, &id);
    }
}

/// How long an agent can go without a heartbeat before it is dropped from the
/// registered roster entirely. Deliberately much longer than
/// `evict_stale_agents`'s timeout: that job frees up run bindings quickly,
/// while this one only forgets the agent once it's clearly not coming back.
const AGENT_ROSTER_RETENTION_MS: i64 = 3 * 24 * 60 * 60 * 1_000; // 3 days

/// Remove agents from the registered roster once they've had no heartbeat for
/// AGENT_ROSTER_RETENTION_MS. Agents that never sent a heartbeat at all (e.g.
/// registered via HTTP but never opened a WS) are left alone — same
/// no-timestamp-means-not-stale rule as `evict_stale_agents`. A VM pool's agents are
/// kept however long their VM has been stopped: the pool matches scenes against them.
pub(super) fn prune_stale_registered_agents(db: &mut Database, pool: Option<&PoolConfig>) {
    let now = now_milliseconds();
    let expired: Vec<String> = db
        .registered_agents
        .keys()
        .filter(|id| {
            !db.agents.contains_key(id.as_str())
                && !pool.is_some_and(|cfg| {
                    db.registered_agents
                        .get(id.as_str())
                        .is_some_and(|a| cfg.is_pool_hostname(&a.hostname))
                })
                && db
                    .agent_last_seen
                    .get(id.as_str())
                    .map(|&last| now - last > AGENT_ROSTER_RETENTION_MS)
                    .unwrap_or(false)
        })
        .cloned()
        .collect();

    for id in expired {
        log::info!(
            "Removing agent {} from registered roster after {} days without connecting",
            id,
            AGENT_ROSTER_RETENTION_MS / 86_400_000
        );
        db.registered_agents.remove(&id);
        db.agent_runs.remove(&id);
        db.software_versions.remove(&id);
        db.last_version_report.remove(&id);
        db.agent_last_seen.remove(&id);
        clear_agent_run_bindings(db, &id);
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

/// How long an agent that dropped its connection (a restart, a network blip) still
/// counts as a candidate for a pending task.
const AGENT_RETURN_GRACE_MS: i64 = 30 * 60 * 1_000; // 30 minutes

/// True when a connected agent, or a rostered one seen within `AGENT_RETURN_GRACE_MS`,
/// could execute `task`.
fn has_eligible_agent(
    db: &Database,
    task: &AgentTask,
    lab_slots: &[LaboratoryAgentSlot],
    now: i64,
    pool: Option<&PoolConfig>,
) -> bool {
    let counts = |agent: &moxidize_core::api::agent::ConnectAgent| {
        !pool.is_some_and(|cfg| cfg.is_pool_hostname(&agent.hostname))
    };
    db.agents
        .values()
        .any(|agent| counts(agent) && matches_task_requirements(agent, task, lab_slots))
        || db.registered_agents.iter().any(|(id, agent)| {
            db.agent_last_seen
                .get(id)
                .is_none_or(|seen| now.saturating_sub(*seen) < AGENT_RETURN_GRACE_MS)
                && counts(agent)
                && matches_task_requirements(agent, task, lab_slots)
        })
}

/// Fail tasks that have been Pending for longer than UNMATCHED_TASK_TIMEOUT_MS
/// and have no agent, connected or recently seen, that could execute them. With a VM
/// pool, fresh tasks are the pool's to time out (its VMs are stopped until leased), and
/// a pool VM does not count as an agent for other tasks: it never gets them.
pub(super) fn expire_unmatched_tasks(db: &mut Database, pool: Option<&PoolConfig>) {
    let now = now_milliseconds();
    let run_ids: Vec<String> = db.runs.keys().cloned().collect();
    for run_id in run_ids {
        let stalled: Vec<u32> = {
            let run = match db.runs.get(&run_id) {
                Some(r) => r,
                None => continue,
            };
            if run.created_at == 0 || now.saturating_sub(run.created_at) < UNMATCHED_TASK_TIMEOUT_MS
            {
                continue;
            }
            let lab_slots: Vec<LaboratoryAgentSlot> = run.lab_slots();
            run.scenario
                .tasks
                .iter()
                .filter(|task| {
                    !has_task_result(run, task.id)
                        && !run.reserved_tasks.contains_key(&task.id)
                        && run.pending_spawns.get(&task.id).is_none()
                        && !is_server_action(&task.action)
                        && !(pool.is_some() && task.requires_fresh_machine)
                        && lease_for(db, &run_id, &task.binding_key).is_none()
                        && !has_eligible_agent(db, task, &lab_slots, now, pool)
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
                    .filter(|t| !has_task_result(run, t.id))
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

/// With an evidence store, a finished run whose bundle is not written yet outlives the
/// window above (its archive is retried every tick), up to this long.
const UNARCHIVED_RUN_RETENTION_MS: i64 = 24 * 60 * 60 * 1_000;

/// `keep_unarchived` is set when an evidence store is configured: dropping a run from
/// memory before its bundle exists loses its evidence.
pub(super) fn prune_completed_runs(db: &mut Database, keep_unarchived: bool) {
    use crate::repository::memory::RunState;
    let now = now_milliseconds();
    db.runs.retain(|_, run| match run.run_state {
        RunState::Completed | RunState::Failed | RunState::Aborted => {
            let retention = if keep_unarchived && !run.archived {
                UNARCHIVED_RUN_RETENTION_MS
            } else {
                COMPLETED_RUN_RETENTION_MS
            };
            run.completed_at.map_or(true, |t| now - t < retention)
        }
        RunState::Running => true,
    });
}

/// Abort runs that have been `Running` for longer than `timeout_ms` (0 disables the check).
///
/// Nothing else ends a run whose task sits with an agent that never reports back. The run
/// is left to the usual archive and prune steps, like any other aborted run. Returns how
/// many runs were aborted, so the caller knows whether there is anything to save.
pub(super) fn expire_stale_runs(db: &mut Database, timeout_ms: i64) -> usize {
    if timeout_ms <= 0 {
        return 0;
    }
    let now = now_milliseconds();
    let stale: Vec<String> = db
        .runs
        .iter()
        .filter(|(_, run)| {
            run.run_state == RunState::Running
                && run.created_at > 0
                && now - run.created_at >= timeout_ms
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in &stale {
        end_run(db, id, RunState::Aborted);
        log::warn!(
            "Run {id} aborted: still running after {} s",
            timeout_ms / 1_000
        );
    }
    stale.len()
}

/// Moves a run to its final state and releases everything it holds: reservations,
/// the agents' cleanup notices, its VMs and the agents' bindings to it. Every path
/// that ends a run (completion, critical failure, stop, stale timeout) goes through
/// here so none of them forgets a step. Saving is left to the caller, which may end
/// several runs before it persists.
pub(super) fn end_run(db: &mut Database, run_id: &str, target: RunState) {
    if let Some(run) = db.runs.get_mut(run_id) {
        if run.run_state == RunState::Running {
            let _ = run.transition_state(target);
        }
        run.completed_at.get_or_insert_with(now_milliseconds);
        run.reserved_tasks.clear();
    }
    db.queue_run_cleanup(run_id);
    release_run_vms(db, run_id);
    for runs in db.agent_runs.values_mut() {
        runs.remove(run_id);
    }
}

/// Queues a restore (when the template has a base snapshot) or a deprovision for
/// every VM the spawners provisioned for the run (`ActiveRun::spawned_vms`, filled
/// from the `vm_id` of each `SpawnVm` result). Each VM is released once.
pub(super) fn release_run_vms(db: &mut Database, run_id: &str) {
    let vms_to_free = match db.runs.get_mut(run_id) {
        Some(run) => std::mem::take(&mut run.spawned_vms),
        None => return,
    };
    for SpawnedVm {
        spawner_id,
        vm_id,
        template_id,
    } in vms_to_free
    {
        let base_snapshot = db
            .agents
            .get(&spawner_id)
            .and_then(|agent| resolve_role_runtime_config(&agent.role))
            .and_then(|config| {
                config
                    .vm_spawn_templates
                    .into_iter()
                    .find(|t| t.id == template_id)
            })
            .and_then(|t| t.base_snapshot);
        match base_snapshot {
            Some(snapshot_name) => {
                db.pending_restores
                    .entry(spawner_id)
                    .or_default()
                    .push_back(moxidize_core::api::agent::VmRestoreRequest {
                        vm_id,
                        snapshot_name,
                    });
            }
            None => {
                db.pending_deprovisions
                    .entry(spawner_id)
                    .or_default()
                    .push_back(vm_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::api::agent::ConnectAgent;

    fn at(h: u32, m: u32, sec: u32) -> chrono::DateTime<chrono::Utc> {
        use chrono::TimeZone;
        chrono::Utc
            .with_ymd_and_hms(2026, 10, 23, h, m, sec)
            .unwrap()
    }

    #[test]
    fn a_quick_run_id_is_qr_then_the_utc_date_and_time_then_the_lab() {
        assert_eq!(
            run_id_base(
                "quickrun-1792744063942",
                Some("windows_micro_x64"),
                at(8, 14, 23)
            ),
            "qr-20261023-081423-windows_micro_x64"
        );
        assert_eq!(
            run_id_base("quickrun-1792744063942", None, at(8, 14, 23)),
            "qr-20261023-081423-default"
        );
    }

    #[test]
    fn other_runs_keep_the_long_id_with_the_scenario_name() {
        let now = at(8, 14, 23);
        assert_eq!(
            run_id_base("Smoke", Some("lab"), now),
            format!("run-Smoke-lab-{}", now.timestamp_millis())
        );
    }

    #[test]
    fn a_taken_id_gets_a_numeric_suffix() {
        let taken = ["qr-1", "qr-1-2"];
        assert_eq!(
            unique_run_id_where("qr-1", |id| taken.contains(&id)),
            "qr-1-3"
        );
        assert_eq!(
            unique_run_id_where("qr-9", |id| taken.contains(&id)),
            "qr-9"
        );
    }

    fn register(db: &mut Database, id: &str, last_seen_ms_ago: Option<i64>) {
        db.registered_agents.insert(
            id.to_string(),
            ConnectAgent {
                id: id.to_string(),
                ..Default::default()
            },
        );
        if let Some(ago) = last_seen_ms_ago {
            db.agent_last_seen
                .insert(id.to_string(), now_milliseconds() - ago);
        }
    }

    const FOUR_MINUTES_MS: i64 = 4 * 60 * 1_000;
    const FOUR_DAYS_MS: i64 = 4 * 24 * 60 * 60 * 1_000;

    fn finished_run(db: &mut Database, id: &str, finished_ago_ms: i64, archived: bool) {
        let mut run = crate::repository::memory::ActiveRun {
            run_id: id.into(),
            run_state: RunState::Completed,
            completed_at: Some(now_milliseconds() - finished_ago_ms),
            archived,
            ..Default::default()
        };
        run.created_at = 1;
        db.runs.insert(id.into(), run);
    }

    const ONE_HOUR_MS: i64 = 60 * 60 * 1_000;

    #[test]
    fn should_keep_a_finished_run_whose_bundle_is_not_written_yet() {
        let mut db = Database::default();
        finished_run(&mut db, "unarchived", 10 * 60 * 1_000, false);
        finished_run(&mut db, "archived", 10 * 60 * 1_000, true);
        prune_completed_runs(&mut db, true);
        assert!(db.runs.contains_key("unarchived"), "evidence would be lost");
        assert!(!db.runs.contains_key("archived"));
    }

    #[test]
    fn an_unarchived_run_is_not_kept_forever() {
        let mut db = Database::default();
        finished_run(
            &mut db,
            "stuck",
            UNARCHIVED_RUN_RETENTION_MS + ONE_HOUR_MS,
            false,
        );
        prune_completed_runs(&mut db, true);
        assert!(!db.runs.contains_key("stuck"));
    }

    #[test]
    fn without_an_evidence_store_finished_runs_leave_after_the_usual_window() {
        let mut db = Database::default();
        finished_run(&mut db, "done", 10 * 60 * 1_000, false);
        finished_run(&mut db, "recent", 60 * 1_000, false);
        prune_completed_runs(&mut db, false);
        assert!(!db.runs.contains_key("done"));
        assert!(db.runs.contains_key("recent"));
    }

    #[test]
    fn a_running_run_is_never_pruned() {
        let mut db = Database::default();
        db.runs.insert(
            "live".into(),
            crate::repository::memory::ActiveRun {
                run_id: "live".into(),
                run_state: RunState::Running,
                ..Default::default()
            },
        );
        prune_completed_runs(&mut db, true);
        prune_completed_runs(&mut db, false);
        assert!(db.runs.contains_key("live"));
    }

    #[test]
    fn evict_stale_agents_keeps_disconnected_agent_in_roster() {
        let mut db = Database::default();
        register(&mut db, "agent-1", Some(FOUR_MINUTES_MS));

        evict_stale_agents(&mut db, None);

        assert!(db.registered_agents.contains_key("agent-1"));
    }

    #[test]
    fn prune_stale_registered_agents_removes_after_retention_window() {
        let mut db = Database::default();
        register(&mut db, "agent-1", Some(FOUR_DAYS_MS));

        prune_stale_registered_agents(&mut db, None);

        assert!(!db.registered_agents.contains_key("agent-1"));
        assert!(!db.agent_last_seen.contains_key("agent-1"));
    }

    #[test]
    fn prune_stale_registered_agents_ignores_recently_seen_agent() {
        let mut db = Database::default();
        register(&mut db, "agent-1", Some(FOUR_MINUTES_MS));

        prune_stale_registered_agents(&mut db, None);

        assert!(db.registered_agents.contains_key("agent-1"));
    }

    #[test]
    fn agent_with_no_heartbeat_is_untouched_by_either_job() {
        let mut db = Database::default();
        register(&mut db, "agent-1", None);

        evict_stale_agents(&mut db, None);
        prune_stale_registered_agents(&mut db, None);

        assert!(db.registered_agents.contains_key("agent-1"));
    }

    fn old_run_with_one_pending_task() -> Database {
        use crate::{domains::scenario::CalculatedScenario, repository::memory::ActiveRun};
        let mut db = Database::default();
        db.runs.insert(
            "run-1".into(),
            ActiveRun {
                run_id: "run-1".into(),
                created_at: now_milliseconds() - 6 * 60 * 1_000,
                scenario: CalculatedScenario {
                    tasks: vec![moxidize_core::tasks::AgentTask {
                        id: 1,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        db
    }

    #[test]
    fn expire_unmatched_tasks_keeps_task_when_matching_agent_was_seen_recently() {
        let mut db = old_run_with_one_pending_task();
        // Rebooting or reconnecting: in the roster, not in the connected set.
        register(&mut db, "agent-1", Some(FOUR_MINUTES_MS));

        expire_unmatched_tasks(&mut db, None);

        assert!(!has_task_result(&db.runs["run-1"], 1));
    }

    #[test]
    fn expire_unmatched_tasks_fails_task_when_matching_agent_is_long_gone() {
        let mut db = old_run_with_one_pending_task();
        register(&mut db, "agent-1", Some(2 * 60 * 60 * 1_000));

        expire_unmatched_tasks(&mut db, None);

        assert!(has_task_result(&db.runs["run-1"], 1));
    }

    #[test]
    fn expire_stale_runs_aborts_only_old_running_runs() {
        use crate::repository::memory::{ActiveRun, RunState};
        let mut db = Database::default();
        let now = now_milliseconds();
        for (id, age) in [("old", 2 * 3_600_000), ("fresh", 1_000)] {
            db.runs.insert(
                id.to_string(),
                ActiveRun {
                    run_id: id.to_string(),
                    created_at: now - age,
                    ..Default::default()
                },
            );
        }

        expire_stale_runs(&mut db, 3_600_000);

        assert_eq!(db.runs["old"].run_state, RunState::Aborted);
        assert!(db.runs["old"].completed_at.is_some());
        assert_eq!(db.runs["fresh"].run_state, RunState::Running);
    }

    #[test]
    fn expire_stale_runs_releases_reservations_and_queues_cleanup() {
        use crate::repository::memory::ActiveRun;
        let mut db = Database::default();
        let mut run = ActiveRun {
            run_id: "old".into(),
            created_at: now_milliseconds() - 2 * 3_600_000,
            ..Default::default()
        };
        run.reserved_tasks.insert(1, "agent-1".into());
        run.state.entry("agent-1".into()).or_default();
        db.runs.insert("old".into(), run);
        db.agent_runs
            .entry("agent-1".into())
            .or_default()
            .insert("old".into());

        expire_stale_runs(&mut db, 3_600_000);

        assert!(db.runs["old"].reserved_tasks.is_empty());
        assert!(db.pending_run_cleanup.contains("agent-1"));
        assert!(!db
            .agent_runs
            .get("agent-1")
            .is_some_and(|runs| runs.contains("old")));
    }

    #[test]
    fn expire_stale_runs_reports_how_many_runs_it_aborted() {
        use crate::repository::memory::ActiveRun;
        let mut db = Database::default();
        let now = now_milliseconds();
        for (id, age) in [("old", 2 * 3_600_000), ("fresh", 1_000)] {
            db.runs.insert(
                id.to_string(),
                ActiveRun {
                    run_id: id.to_string(),
                    created_at: now - age,
                    ..Default::default()
                },
            );
        }

        assert_eq!(expire_stale_runs(&mut db, 3_600_000), 1);
        assert_eq!(expire_stale_runs(&mut db, 3_600_000), 0);
        assert_eq!(expire_stale_runs(&mut db, 0), 0);
    }

    #[test]
    fn expire_stale_runs_is_disabled_by_zero_timeout() {
        use crate::repository::memory::{ActiveRun, RunState};
        let mut db = Database::default();
        db.runs.insert(
            "old".into(),
            ActiveRun {
                created_at: 1,
                ..Default::default()
            },
        );

        expire_stale_runs(&mut db, 0);

        assert_eq!(db.runs["old"].run_state, RunState::Running);
    }
}
