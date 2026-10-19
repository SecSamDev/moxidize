use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use crate::{
    repository::{
        memory::{
            ActiveRun, PendingSpawnRequest, QueuedTriggeredRun, ScenarioOrigin,
            TriggeredScenarioExecution,
        },
        Repository,
    },
    utils::now_milliseconds,
};

use super::{
    evidence::EvidenceStore,
    expectations::{ExpectationResult, ObservedExchange},
    ServerServices,
};

pub use archive::archive_all_finished;
use moxidize_core::{
    action::TestActionType,
    api::{
        agent::{
            AgentRole, BuildResult, BuildTask, ConnectAgent, Os, RoleRuntimeConfig,
            SoftwareVersion, SoftwareVersionReport, VmTemplate,
        },
        user_actions::QuickRunConfig,
        ReportData, SceneReport, SceneTaskReport, TaskAgentResult, TestingReport,
    },
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
    scenario::{
        BuildConfig, EnvironmentSelector, LaboratoryAgentSlot, ScenarioSummary, ScenarioSyncStatus,
        SceneExecutionStrategy, SceneMachineEnvironment, ScenePreparationActions, TestScenario,
        TestScene, TestingScenarioSummary,
    },
    tasks::{AgentTask, AgentTaskResult, TaskState},
};

/// Hashes a scenario's content, ignoring `name`, so renaming a clone doesn't count as a change.
fn scenario_content_hash(scenario: &TestScenario) -> u64 {
    let mut normalized = scenario.clone();
    normalized.name = String::new();
    let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

mod archive;
mod lifecycle;
mod matching;
mod server_tasks;
mod traffic;
mod triggers;

const SPAWN_TASK_OFFSET: u32 = 1_000_000_000;
const MAX_VERSIONS_PER_REPORT: usize = 1024;
const MAX_INLINE_SCENARIO_BYTES: usize = 65_536;
const MAX_OVERRIDE_ENTRIES: usize = 256;
const MAX_OVERRIDE_VALUE_LEN: usize = 1_024;

pub struct ProductionService {
    repo: Arc<dyn Repository>,
    /// Recently proxied exchanges, for expectation evaluation. Lock order: `db`
    /// first, then `traffic`.
    traffic: Arc<Mutex<traffic::TrafficBuffer>>,
    /// Where finished and stopped runs are archived, when configured.
    evidence: Option<Arc<EvidenceStore>>,
    /// Per-agent log directory, so a run's bundle can carry its share of the logs.
    log_dir: Option<std::path::PathBuf>,
    /// The workspace agents download from (`files/`, then the old flat layout); when set,
    /// a run whose files are not there is refused at start.
    workspace_dir: Option<std::path::PathBuf>,
    /// Profiles offered to runs (see `moxidize_core::profile`); replaced on reload.
    profiles: Arc<std::sync::RwLock<moxidize_core::profile::ProfileSet>>,
}
impl ProductionService {
    pub fn new(repo: impl Repository + 'static) -> Self {
        Self::new_with_evidence(repo, None)
    }

    pub fn new_with_evidence(
        repo: impl Repository + 'static,
        evidence: Option<Arc<EvidenceStore>>,
    ) -> Self {
        Self::new_with_evidence_and_logs(repo, evidence, None)
    }

    /// Refuse runs whose declared files are missing from `dir`.
    pub fn with_workspace_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.workspace_dir = Some(dir);
        self
    }

    pub fn new_with_evidence_and_logs(
        repo: impl Repository + 'static,
        evidence: Option<Arc<EvidenceStore>>,
        log_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let tick_logs = log_dir.clone();
        let tick_profiles_owner: Arc<std::sync::RwLock<moxidize_core::profile::ProfileSet>> =
            Arc::default();
        let tick_profiles = tick_profiles_owner.clone();
        let repo: Arc<dyn Repository> = Arc::new(repo);
        let tick_evidence = evidence.clone();
        let db = repo.db().clone();
        let traffic: Arc<Mutex<traffic::TrafficBuffer>> = Arc::default();
        let tick_traffic = traffic.clone();
        // Only start the background lifecycle task when a Tokio runtime is present.
        // In unit tests that use #[test] (not #[tokio::test]) there is no runtime.
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
                ticker.tick().await; // skip the immediate first tick
                loop {
                    ticker.tick().await;
                    let mut db = db.lock().unwrap_or_else(|p| p.into_inner());
                    triggers::maybe_activate_next_triggered_scenario(
                        &mut db,
                        tick_logs.as_deref(),
                        &tick_profiles.read().unwrap_or_else(|p| p.into_inner()),
                    );
                    lifecycle::expire_pending_spawns(&mut db);
                    lifecycle::expire_pending_builds(&mut db);
                    lifecycle::expire_unmatched_tasks(&mut db);
                    lifecycle::evict_stale_agents(&mut db);
                    lifecycle::prune_stale_registered_agents(&mut db);
                    // Archive before pruning: the bundle outlives the in-memory run.
                    if let Some(store) = &tick_evidence {
                        archive::archive_finished_runs_with_logs(
                            &mut db,
                            store,
                            tick_logs.as_deref(),
                        );
                    }
                    lifecycle::prune_completed_runs(&mut db);
                    // Deadlines of expectations nothing new arrived for.
                    let traffic = tick_traffic.lock().unwrap_or_else(|p| p.into_inner());
                    server_tasks::evaluate_open_expectations(&mut db, &traffic, now_milliseconds());
                }
            });
        }
        Self {
            repo,
            traffic,
            evidence,
            log_dir,
            workspace_dir: None,
            profiles: tick_profiles_owner,
        }
    }

    /// The report of an archived run (the newest one without an id), read from its bundle.
    fn archived_report(&self, run_id: Option<&str>) -> Option<TestingReport> {
        let store = self.evidence.as_ref()?;
        let id = match run_id {
            Some(id) => id.to_string(),
            None => store.list().first()?.run_id.clone(),
        };
        let json: serde_json::Value =
            serde_json::from_slice(&store.read_bundle_file(&id, "report.json")?).ok()?;
        let data: moxidize_core::api::ReportData =
            serde_json::from_value(json.get("report")?.clone()).ok()?;
        let markdown = String::from_utf8(store.read_bundle_file(&id, "report.md")?).ok()?;
        Some(TestingReport {
            id: data.id.clone(),
            date: data.date,
            data,
            report: markdown,
        })
    }

    /// Marks the unfinished run(s) `Aborted` and writes their bundle. `only` limits it
    /// to one run. Without an evidence store this is a no-op, as before.
    fn archive_stopped(&self, db: &mut crate::repository::memory::Database, only: Option<&str>) {
        let Some(store) = &self.evidence else {
            return;
        };
        let now = now_milliseconds();
        for (id, run) in db.runs.iter_mut() {
            if only.map_or(true, |o| o == id)
                && run
                    .transition_state(crate::repository::memory::RunState::Aborted)
                    .is_ok()
            {
                run.completed_at = Some(now);
            }
        }
        archive::archive_finished_runs_with_logs(db, store, self.log_dir.as_deref());
    }

    /// Whether a failed result of task `id` is only noted: scene-cleanup tasks are best
    /// effort (see `AgentTask::ignore_failure`).
    pub(super) fn failure_is_ignored(run: &crate::repository::memory::ActiveRun, id: u32) -> bool {
        run.scenario
            .tasks
            .iter()
            .find(|t| t.id == id)
            .is_some_and(|t| t.ignore_failure)
    }

    /// Records a task result and advances the run: critical-failure abort, run
    /// completion, VM release. Works on an already locked database so both agent
    /// results and server-evaluated expectations go through the same path.
    pub(super) fn record_result(
        db: &mut crate::repository::memory::Database,
        task: AgentTaskResult,
    ) {
        log::info!("Task completed: {}-{}", task.agent, task.id);
        if task.action == TestActionType::SpawnVm {
            let target = Self::target_task_id_for_spawn_result(db, &task);
            if let Some((target_run_id, task_id)) = target {
                if let Some(run) = db.runs.get_mut(&target_run_id) {
                    run.pending_spawns.remove(&task_id);
                    run.reserved_tasks.remove(&task_id);
                }
                if let Err(err) = &task.result {
                    lifecycle::mark_task_failed(
                        db,
                        &target_run_id,
                        task_id,
                        &task.agent,
                        format!("SpawnVm failed for task {}: {}", task_id, err),
                    );
                }
            }
        }
        let agent_id = task.agent.clone();
        let task_id = task.id;
        let task_failed = task.result.is_err();
        let task_error_msg = task.result.as_ref().err().map(|e| e.to_string());
        let run_id_for_task: Option<String> = db
            .runs
            .iter()
            .find(|(_, run)| run.reserved_tasks.contains_key(&task_id))
            .map(|(id, _)| id.clone())
            .or_else(|| {
                db.runs
                    .contains_key(&task.run_id)
                    .then(|| task.run_id.clone())
            });
        db.set_task(task);

        // H2: If a critical task failed, abort the run immediately by marking all
        // remaining pending tasks as failed and setting run state to Failed.
        if task_failed {
            if let Some(run_id) = &run_id_for_task {
                let is_critical = db
                    .runs
                    .get(run_id)
                    .and_then(|run| run.scenario.tasks.iter().find(|t| t.id == task_id))
                    .map(|t| t.critical)
                    .unwrap_or(false);
                if is_critical {
                    let error_msg =
                        task_error_msg.unwrap_or_else(|| "critical task failed".to_string());
                    let pending_ids: Vec<u32> = db
                        .runs
                        .get(run_id)
                        .map(|run| {
                            run.scenario
                                .tasks
                                .iter()
                                .filter(|t| !matching::has_task_result(run, t.id))
                                .map(|t| t.id)
                                .collect()
                        })
                        .unwrap_or_default();
                    log::warn!(
                        "Run {}: critical task {} failed — aborting {} remaining task(s): {}",
                        run_id,
                        task_id,
                        pending_ids.len(),
                        error_msg
                    );
                    let abort_msg =
                        format!("Aborted: critical task {} failed: {}", task_id, error_msg);
                    for pending_id in pending_ids {
                        lifecycle::mark_task_failed(
                            db,
                            run_id,
                            pending_id,
                            "server",
                            abort_msg.clone(),
                        );
                    }
                    if let Some(run) = db.runs.get_mut(run_id) {
                        let _ = run.transition_state(crate::repository::memory::RunState::Failed);
                        run.completed_at = Some(now_milliseconds());
                        run.reserved_tasks.clear();
                    }
                    for runs in db.agent_runs.values_mut() {
                        runs.remove(run_id);
                    }
                    db.save();
                    return;
                }
            }
        }

        if let Some(run_id) = run_id_for_task {
            let all_done = db
                .runs
                .get(&run_id)
                .map(|run| {
                    run.scenario
                        .tasks
                        .iter()
                        .all(|t| matching::has_task_result(run, t.id))
                })
                .unwrap_or(false);
            if all_done {
                let any_failed = db
                    .runs
                    .get(&run_id)
                    .map(|run| {
                        run.state.values().any(|agent_state| {
                            agent_state.results.iter().any(|(id, r)| {
                                r.result.is_err() && !Self::failure_is_ignored(run, *id)
                            })
                        })
                    })
                    .unwrap_or(false);
                if let Some(run) = db.runs.get_mut(&run_id) {
                    let target = if any_failed {
                        crate::repository::memory::RunState::Failed
                    } else {
                        crate::repository::memory::RunState::Completed
                    };
                    let _ = run.transition_state(target);
                    run.completed_at = Some(now_milliseconds());
                    log::info!("Run {} finished with state {:?}", run_id, run.run_state);
                }
                let vms_to_free: Vec<(String, String, String)> = db
                    .vm_pool
                    .iter()
                    .flat_map(|(spawner_id, state)| {
                        state
                            .active_vms
                            .iter()
                            .filter(|vm| vm.agent_id.as_deref() == Some(&run_id))
                            .map(|vm| {
                                (spawner_id.clone(), vm.vm_id.clone(), vm.template_id.clone())
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                for (spawner_id, vm_id, template_id) in vms_to_free {
                    // Inlined equivalent of get_agent_role_config: `db` is already
                    // locked in this method, and that helper re-locks it internally.
                    let base_snapshot = db
                        .agents
                        .get(&spawner_id)
                        .and_then(|agent| matching::resolve_role_runtime_config(&agent.role))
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
                for runs in db.agent_runs.values_mut() {
                    runs.remove(&run_id);
                }
            }
        }
        if let Some(runs) = db.agent_runs.get(&agent_id) {
            if runs.is_empty() {
                db.agent_runs.remove(&agent_id);
            }
        }
        db.save();
    }

    /// Builds the report of a run from the database. Without an id it is the most
    /// recently created run.
    pub(super) fn build_report(
        db: &crate::repository::memory::Database,
        run_id: Option<&str>,
    ) -> MoxidizeResult<TestingReport> {
        let run = match run_id {
            Some(id) => db
                .runs
                .get(id)
                .ok_or_else(|| MoxidizeError::NotFound("not found".to_string()))?,
            None => db
                .runs
                .values()
                .max_by_key(|r| r.created_at)
                .ok_or_else(|| MoxidizeError::NotFound("not found".to_string()))?,
        };
        let scenario = &run.scenario;
        let state = &run.state;
        let now = now_milliseconds();
        let agents_total = state.len();

        // Build structured ReportData first, then derive markdown from it.
        let mut scene_map: BTreeMap<u32, SceneReport> = BTreeMap::new();
        for task in &scenario.tasks {
            let scene_entry = scene_map.entry(task.scene_id).or_insert_with(|| {
                let name = scenario
                    .scenes
                    .get(&task.scene_id)
                    .cloned()
                    .unwrap_or_else(|| "Unknown scene".to_string());
                SceneReport {
                    id: task.scene_id,
                    name,
                    status: String::new(),
                    passed: 0,
                    failed: 0,
                    total: 0,
                    tasks: Vec::new(),
                }
            });

            let task_type: &str = (&task.action).into();
            let mut task_report = SceneTaskReport {
                id: task.id,
                action: task_type.to_string(),
                phase_index: task.phase_index,
                is_preparation: task.preparation,
                results: Vec::new(),
            };

            for (agent, agent_state) in state.iter() {
                let hostname = db
                    .agents
                    .get(agent.as_str())
                    .map(|v| v.hostname.clone())
                    .unwrap_or_default();
                let agent_result = match agent_state.results.get(&task.id) {
                    Some(r) => {
                        let (status, error) = match &r.result {
                            Ok(_) => ("pass".to_string(), None),
                            // A failed cleanup is reported but does not fail the scene.
                            Err(e) if task.ignore_failure => {
                                ("ignored".to_string(), Some(e.to_string()))
                            }
                            Err(e) => ("fail".to_string(), Some(e.to_string())),
                        };
                        let duration = if r.start > 0 && r.end > 0 {
                            Some(r.end - r.start)
                        } else {
                            None
                        };
                        TaskAgentResult {
                            agent: agent.clone(),
                            hostname,
                            status,
                            error,
                            start_ms: if r.start > 0 { Some(r.start) } else { None },
                            end_ms: if r.end > 0 { Some(r.end) } else { None },
                            duration_ms: duration,
                        }
                    }
                    None => TaskAgentResult {
                        agent: agent.clone(),
                        hostname,
                        status: "pending".to_string(),
                        error: None,
                        start_ms: None,
                        end_ms: None,
                        duration_ms: None,
                    },
                };
                task_report.results.push(agent_result);
            }

            scene_entry.tasks.push(task_report);
        }

        // Compute per-scene pass/fail and track which agents passed every scene.
        let mut global_passing: BTreeSet<String> = state.keys().cloned().collect();
        for scene in scene_map.values_mut() {
            let mut scene_ok: BTreeSet<String> = state.keys().cloned().collect();
            for task in &scene.tasks {
                for r in &task.results {
                    if r.status != "pass" && r.status != "ignored" {
                        scene_ok.remove(&r.agent);
                    }
                }
            }
            scene.passed = scene_ok.len();
            scene.failed = agents_total.saturating_sub(scene.passed);
            scene.total = agents_total;
            scene.status = if scene.passed == agents_total {
                "pass".to_string()
            } else if scene.passed == 0 {
                "fail".to_string()
            } else {
                "partial".to_string()
            };
            for agent in state.keys() {
                if !scene_ok.contains(agent) {
                    global_passing.remove(agent);
                }
            }
        }

        let passed_agents = global_passing.len();
        let overall_status = if passed_agents == agents_total {
            "pass"
        } else if passed_agents == 0 && agents_total > 0 {
            "fail"
        } else {
            "partial"
        };

        let data = ReportData {
            id: scenario.name.clone(),
            run_id: run.run_id.clone(),
            date: now,
            scenario_name: scenario.name.clone(),
            status: overall_status.to_string(),
            total_agents: agents_total,
            passed_agents,
            scenes: scene_map.into_values().collect(),
            expectations: expectation_reports(run),
        };

        let report = render_report_markdown(&data);
        Ok(TestingReport {
            date: now,
            id: data.id.clone(),
            report,
            data,
        })
    }

    /// Loads the scenario files under `dir` (see `moxidize_core::scenario_loader`) and
    /// replaces the file scenarios in one step. Files that fail are reported and skipped.
    /// If nothing at all could be loaded because of errors, the scenarios already loaded
    /// are kept: a typo must not empty the list.
    pub(crate) fn reload_scenarios_from(
        &self,
        dir: &std::path::Path,
    ) -> moxidize_core::api::ReloadOutcome {
        let report = moxidize_core::scenario_loader::load_scenarios(dir);
        for e in &report.errors {
            log::warn!("Scenario file {}: {}", e.file, e.message);
        }
        let errors = report.errors;
        let mut current = self
            .repo
            .scenarios()
            .write()
            .unwrap_or_else(|p| p.into_inner());
        if report.scenarios.is_empty() && !errors.is_empty() && !current.is_empty() {
            log::error!(
                "Reload of {} loaded nothing ({} error(s)); keeping the {} scenario(s) already loaded",
                dir.display(),
                errors.len(),
                current.len()
            );
            return moxidize_core::api::ReloadOutcome {
                loaded: current.len(),
                errors,
                kept_previous: true,
                ..Default::default()
            };
        }
        *current = report.scenarios.into_iter().map(|l| l.scenario).collect();
        log::info!(
            "Reloaded {} scenarios from {} ({} file(s) skipped)",
            current.len(),
            dir.display(),
            errors.len()
        );
        moxidize_core::api::ReloadOutcome {
            loaded: current.len(),
            errors,
            kept_previous: false,
            ..Default::default()
        }
    }

    /// Re-reads the profiles directory. Profiles that fail to load are reported and left
    /// out; the previous set stays when nothing loads but something failed.
    fn reload_profiles_from(
        &self,
        dir: &std::path::Path,
    ) -> (usize, Vec<moxidize_core::api::ScenarioLoadError>) {
        let load = moxidize_core::profile::load_profiles(dir);
        for e in &load.errors {
            log::warn!("Profile {}: {}", e.file, e.message);
        }
        let mut current = self.profiles.write().unwrap_or_else(|p| p.into_inner());
        if load.set.is_empty() && !load.errors.is_empty() && !current.is_empty() {
            log::error!(
                "Reload of profiles in {} loaded nothing ({} error(s)); keeping the {} already loaded",
                dir.display(),
                load.errors.len(),
                current.len()
            );
            return (current.len(), load.errors);
        }
        *current = load.set;
        (current.len(), load.errors)
    }

    /// Loads the profiles at startup (call once, after construction).
    pub fn load_profiles_from(&self, dir: &std::path::Path) {
        let (n, errors) = self.reload_profiles_from(dir);
        log::info!(
            "Loaded {} profile(s) from {} ({} file(s) skipped)",
            n,
            dir.display(),
            errors.len()
        );
    }

    fn build_task_from_config(cfg: &BuildConfig) -> BuildTask {
        BuildTask {
            name: cfg.name.clone(),
            source_url: cfg.source.clone(),
            build_command: cfg.build_command.clone(),
            output_artifact_name: cfg.output_artifact.clone(),
            tags: cfg.builder_tags.clone(),
        }
    }

    fn available_tester_for_task(
        db: &crate::repository::memory::Database,
        run: &ActiveRun,
        task: &AgentTask,
    ) -> bool {
        if task.requires_fresh_machine {
            return false;
        }
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run
            .scenario
            .lab
            .as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();
        db.agents.values().any(|agent| {
            if !agent.role.is_executor() {
                return false;
            }
            matching::matches_task_requirements(agent, task, &lab_agent_slots)
        })
    }

    fn reserve_pending_spawn_for_tester(
        db: &mut crate::repository::memory::Database,
        tester: &ConnectAgent,
    ) {
        let mut found: Option<(String, u32)> = None;
        for (run_id, run) in &db.runs {
            if let Some(task_id) = run
                .pending_spawns
                .iter()
                .find(|(_, pending)| match &pending.required_os {
                    Some(required_os) => &tester.os == required_os,
                    None => true,
                })
                .map(|(id, _)| *id)
            {
                found = Some((run_id.clone(), task_id));
                break;
            }
        }
        if let Some((run_id, task_id)) = found {
            if let Some(run) = db.runs.get_mut(&run_id) {
                run.reserved_tasks.insert(task_id, tester.id.clone());
                run.pending_spawns.remove(&task_id);
            }
        }
    }

    fn create_spawn_task(task: &AgentTask, spawner_id: &str, template_id: &str) -> AgentTask {
        if task.id >= SPAWN_TASK_OFFSET {
            log::error!(
                "Task {} ID >= SPAWN_TASK_OFFSET ({}): spawn task ID will collide with a regular task. \
                 Reduce scenario complexity or increase SPAWN_TASK_OFFSET.",
                task.id, SPAWN_TASK_OFFSET
            );
        }
        let mut parameters = TestParameters::new();
        parameters.insert("target_task_id", TestParameter::U64(task.id as u64));
        parameters.insert("template_id", TestParameter::Text(template_id.to_string()));
        if let Some(os) = &task.required_os {
            let os_str: &str = os.clone().into();
            parameters.insert("requested_os", TestParameter::Text(os_str.to_string()));
        }
        AgentTask {
            id: SPAWN_TASK_OFFSET.saturating_add(task.id),
            run_id: task.run_id.clone(),
            trace_id: task.trace_id.clone(),
            scene_id: task.scene_id,
            phase_index: task.phase_index,
            agent: spawner_id.to_string(),
            limit: 60_000,
            preparation: true,
            required_role: AgentRole::VmSpawner,
            required_os: None,
            required_agent_id: Some(spawner_id.to_string()),
            binding_key: format!("spawn:{}", task.id),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            action: TestActionType::SpawnVm,
            parameters,
            scenario_context: None,
            state: TaskState::Pending,
        }
    }

    fn target_task_id_for_spawn_result(
        db: &crate::repository::memory::Database,
        task: &AgentTaskResult,
    ) -> Option<(String, u32)> {
        let task_id_hint = task
            .parameters
            .get("target_task_id")
            .and_then(|v| u64::try_from(v).ok())
            .map(|v| v as u32);
        for (run_id, run) in &db.runs {
            if let Some(task_id) = task_id_hint {
                if run.scenario.tasks.iter().any(|t| t.id == task_id) {
                    return Some((run_id.clone(), task_id));
                }
            }
            if let Some(pending) = run
                .pending_spawns
                .values()
                .find(|p| p.spawn_task_id == task.id)
            {
                return Some((run_id.clone(), pending.task_id));
            }
        }
        None
    }

    fn get_task_from_run(
        db: &crate::repository::memory::Database,
        run_id: &str,
        agent: &ConnectAgent,
    ) -> Option<AgentTask> {
        let run = db.runs.get(run_id)?;
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run
            .scenario
            .lab
            .as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();

        // M1: O(1) active scene/phase — front of the pre-sorted pending queue.
        // Falls back to full scan when the queue is absent (old persisted runs).
        let (active_scene_id, active_phase) = if !run.pending_queue.is_empty() {
            let &(s, p, _) = run.pending_queue.first().unwrap();
            (s, p)
        } else {
            // Legacy path for runs that pre-date the pending_queue field.
            let active_scene_id = run
                .scenario
                .tasks
                .iter()
                .filter(|t| {
                    !matching::is_server_action(&t.action) && !matching::has_task_result(run, t.id)
                })
                .map(|t| t.scene_id)
                .min()?;
            let active_phase = run
                .scenario
                .tasks
                .iter()
                .filter(|t| {
                    t.scene_id == active_scene_id
                        && !matching::is_server_action(&t.action)
                        && !matching::has_task_result(run, t.id)
                })
                .map(|t| t.phase_index)
                .next()?;
            (active_scene_id, active_phase)
        };

        for task in &run.scenario.tasks {
            if matching::is_server_action(&task.action) {
                continue;
            }
            if task.scene_id != active_scene_id || task.phase_index != active_phase {
                continue;
            }
            if matching::has_task_result(run, task.id) {
                continue;
            }
            if let Some(owner) = run.reserved_tasks.get(&task.id) {
                if owner != &agent.id {
                    continue;
                }
            } else if task.requires_fresh_machine && agent.role.is_executor() {
                continue;
            }
            // Iterate sequencing: only dispatch this agent's copy of an iterate task once
            // all earlier agents' copies (lower task IDs, same scene/phase) have results.
            // M1: use BTreeSet range instead of full Vec scan when queue is available.
            if task.execution_strategy == SceneExecutionStrategy::Iterate {
                let any_predecessor_incomplete = if !run.pending_queue.is_empty() {
                    run.pending_queue
                        .range(
                            (active_scene_id, active_phase, 0)
                                ..(active_scene_id, active_phase, task.id),
                        )
                        .next()
                        .is_some()
                } else {
                    run.scenario.tasks.iter().any(|earlier| {
                        earlier.id < task.id
                            && earlier.scene_id == task.scene_id
                            && earlier.phase_index == task.phase_index
                            && earlier.execution_strategy == SceneExecutionStrategy::Iterate
                            && !matching::has_task_result(run, earlier.id)
                    })
                };
                if any_predecessor_incomplete {
                    continue;
                }
            }
            if !matching::task_binding_allows_agent(run, task, agent) {
                continue;
            }
            if !matching::matches_task_requirements(agent, task, &lab_agent_slots) {
                continue;
            }
            // wait_for_build: hold Download tasks until the named build has completed.
            if task.action == moxidize_core::action::TestActionType::Download {
                if let Some(build_name) = task
                    .parameters
                    .get("wait_for_build")
                    .and_then(|v| String::try_from(v).ok())
                {
                    if run.pending_build_names.contains(&build_name) {
                        log::debug!(
                            "Download task {} waiting for build '{}'",
                            task.id,
                            build_name
                        );
                        continue;
                    }
                }
            }

            let mut t = task.clone();
            t.run_id = run_id.to_string();
            t.trace_id = run.trace_id.clone();
            return Some(t);
        }
        None
    }

    fn maybe_spawn_for_waiting_task(
        &self,
        db: &mut crate::repository::memory::Database,
        run_id: &str,
        spawner: &ConnectAgent,
    ) -> Option<AgentTask> {
        if spawner.capabilities.max_concurrent_vms > 0
            && spawner.capabilities.available_capacity == 0
        {
            return None;
        }

        let candidate: Option<(AgentTask, String)> = {
            let run = db.runs.get(run_id)?;
            run.scenario.tasks.iter().find_map(|task| {
                if !task.required_role.is_executor() || !task.requires_fresh_machine {
                    return None;
                }
                if matching::is_server_action(&task.action) {
                    return None;
                }
                if matching::has_task_result(run, task.id) {
                    return None;
                }
                if run.reserved_tasks.contains_key(&task.id) {
                    return None;
                }
                if run.pending_spawns.contains_key(&task.id) {
                    return None;
                }
                let template_id = run
                    .scenario
                    .tasks
                    .iter()
                    .find(|t| t.id == task.id)
                    .and_then(|_| None::<String>)
                    .or_else(|| matching::template_for_os(spawner, &task.required_os))?;
                Some((task.clone(), template_id))
            })
        };
        let (task, template_id) = candidate?;
        let mut spawn_task = Self::create_spawn_task(&task, &spawner.id, &template_id);
        spawn_task.run_id = run_id.to_string();
        let run = db.runs.get_mut(run_id)?;
        run.pending_spawns.insert(
            task.id,
            PendingSpawnRequest {
                task_id: task.id,
                spawn_task_id: spawn_task.id,
                spawner_id: spawner.id.clone(),
                template_id,
                required_os: task.required_os.clone(),
                created_at: now_milliseconds(),
            },
        );
        run.reserved_tasks.insert(spawn_task.id, spawner.id.clone());
        Some(spawn_task)
    }
}

/// One line per traffic expectation of the run, with what each concluded.
fn expectation_reports(run: &ActiveRun) -> Vec<moxidize_core::api::ExpectationReport> {
    run.scenario
        .tasks
        .iter()
        .filter(|t| matching::is_server_action(&t.action))
        .map(|t| {
            let action: &str = (&t.action).into();
            let result = run
                .state
                .iter()
                .find_map(|(agent, st)| st.results.get(&t.id).map(|r| (agent.clone(), r.clone())));
            let outcome = run
                .expectation_outcomes
                .get(&t.id)
                .cloned()
                .unwrap_or_default();
            let (agent, status, message) = match &result {
                Some((agent, r)) => match &r.result {
                    Ok(()) => (agent.clone(), "pass", outcome.message.clone()),
                    Err(e) => (agent.clone(), "fail", e.to_string()),
                },
                None => (String::new(), "pending", String::new()),
            };
            moxidize_core::api::ExpectationReport {
                task_id: t.id,
                action: action.to_string(),
                agent,
                status: status.to_string(),
                message,
                matched: outcome.matched,
                passed: outcome.passed,
                failed: outcome.failed,
                passing_seqs: outcome.passing_seqs,
                failing_seqs: outcome.failing_seqs,
            }
        })
        .collect()
}

fn seqs_text(seqs: &[u64]) -> String {
    seqs.iter()
        .map(|s| format!("#{s}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_report_markdown(data: &ReportData) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("# ");
    out.push_str(&data.scenario_name);
    out.push('\n');
    out.push('\n');
    for scene in &data.scenes {
        out.push_str("## ");
        out.push_str(&scene.name);
        out.push('\n');
        out.push_str("\n<details>\n<summary>Show test</summary>\n\n");
        out.push_str("|ID|State|Action|Agent|Hostname|Error|\n");
        out.push_str("|-----|-----|-----|-----|-----|-----|\n");
        for task in &scene.tasks {
            for r in &task.results {
                let icon = match r.status.as_str() {
                    "pass" => "✅",
                    "fail" => "❌",
                    "ignored" => "⚠️",
                    _ => "🕔",
                };
                let error = r.error.as_deref().unwrap_or("");
                out.push_str(&format!(
                    "|{}|{}|{}|{}|{}|{}|\n",
                    task.id, icon, task.action, r.agent, r.hostname, error
                ));
            }
        }
        out.push_str("\n</details>\n");
        out.push_str(&format!("**Resume {}/{}**\n\n", scene.passed, scene.total));
    }
    if !data.expectations.is_empty() {
        out.push_str("## Traffic expectations\n\n");
        out.push_str(
            "|ID|State|Action|Agent|Matched|Passed|Failed|Evidence (capture #seq)|Detail|\n\
             |---|---|---|---|---|---|---|---|---|\n",
        );
        for e in &data.expectations {
            let icon = match e.status.as_str() {
                "pass" => "✅",
                "fail" => "❌",
                _ => "🕔",
            };
            let evidence = if e.status == "fail" {
                seqs_text(&e.failing_seqs)
            } else {
                seqs_text(&e.passing_seqs)
            };
            out.push_str(&format!(
                "|{}|{}|{}|{}|{}|{}|{}|{}|{}|\n",
                e.task_id,
                icon,
                e.action,
                e.agent,
                e.matched,
                e.passed,
                e.failed,
                evidence,
                e.message.replace('|', "\\|")
            ));
        }
        out.push('\n');
    }
    let status_icon = if data.passed_agents == data.total_agents {
        "✅"
    } else {
        "❌"
    };
    out.push_str(&format!(
        "**Resume {}/{} {}**\n",
        data.passed_agents, data.total_agents, status_icon
    ));
    out
}

fn build_run_summary(
    run_id: &str,
    run: &crate::repository::memory::ActiveRun,
) -> super::RunSummary {
    let total_tasks = run.scenario.tasks.len();
    let completed_tasks = run
        .state
        .values()
        .map(|s| s.results.len())
        .sum::<usize>()
        .min(total_tasks);
    super::RunSummary {
        run_id: run_id.to_string(),
        scenario: run.scenario.name.clone(),
        total_tasks,
        completed_tasks,
        pending_tasks: total_tasks.saturating_sub(completed_tasks),
        state: run.run_state.clone(),
    }
}

/// What a caller adds to a scenario when starting a run.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Profiles to apply after the scenario's `default_profiles`.
    pub profiles: Vec<String>,
    /// Explicit `--param` / `--var` values: they win over profiles.
    pub parameter_overrides: std::collections::BTreeMap<String, String>,
    pub variable_overrides: std::collections::BTreeMap<String, String>,
    /// The name to show in messages and run listings when the scenario being started is a
    /// transient copy (a quick run): the name of the scenario it was copied from.
    pub display_name: Option<String>,
}

/// What was applied to a run, for the record.
pub(super) struct AppliedValues {
    pub profiles: Vec<String>,
    pub values: std::collections::BTreeMap<String, String>,
}

impl ProductionService {
    /// Replaces the profiles the server offers (startup and reload).
    pub fn set_profiles(&self, set: moxidize_core::profile::ProfileSet) {
        *self.profiles.write().unwrap_or_else(|p| p.into_inner()) = set;
    }

    /// Applies `default_profiles`, the run's profiles and its explicit overrides to the
    /// working copy of the scenario, then checks `required_variables`.
    fn apply_run_values(
        &self,
        scenario: &mut TestScenario,
        lab_id: Option<&str>,
        opts: &RunOptions,
    ) -> MoxidizeResult<AppliedValues> {
        use moxidize_core::profile::{apply_profiles, apply_values, OsBuckets};
        let names: Vec<String> = scenario
            .default_profiles
            .iter()
            .chain(opts.profiles.iter())
            .cloned()
            .collect();
        let set = self.profiles.read().unwrap_or_else(|p| p.into_inner());
        let chain = set.resolve(&names).map_err(|e| {
            MoxidizeError::InvalidInput(format!("Scenario '{}': {}", scenario.name, e))
        })?;
        apply_profiles(scenario, lab_id, &chain);
        let mut values = std::collections::BTreeMap::new();
        for p in &chain {
            values.extend(p.text_variables());
        }

        let mut vars = moxidize_core::variables::ScenarioVariables::default();
        for (k, v) in &opts.variable_overrides {
            vars.global.insert(k, TestParameter::Text(v.clone()));
            values.insert(k.clone(), v.clone());
        }
        let mut params = moxidize_core::parameters::ScenarioParameters::default();
        for (k, v) in &opts.parameter_overrides {
            params.global.insert(k, TestParameter::Text(v.clone()));
        }
        apply_values(scenario, lab_id, &vars, &params);

        let merged =
            scenario.merge_variables_with_lab(scenario.get_laboratory(lab_id.unwrap_or("")));
        let missing: Vec<&String> = scenario
            .required_variables
            .iter()
            .filter(|name| {
                !merged
                    .buckets()
                    .iter()
                    .any(|b| b.contains_key(name.as_str()))
            })
            .collect();
        if !missing.is_empty() {
            return Err(MoxidizeError::InvalidInput(format!(
                "Scenario '{}' needs a value for: {}.\nPass a profile (--profile NAME; available: {}) or --var NAME=VALUE.",
                scenario.name,
                missing.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
                match set.names().join(", ") {
                    n if n.is_empty() => "none".to_string(),
                    n => n,
                }
            )));
        }
        for p in crate::domains::scenario::unresolved_references(scenario, &merged) {
            log::warn!("Scenario '{}': {}", scenario.name, p);
        }
        Ok(AppliedValues {
            profiles: names,
            values: crate::domains::scenario::mask_secret_values(values),
        })
    }

    /// Starts a run. `opts` carries what the caller chose on top of the template: profiles
    /// (after the scenario's `default_profiles`) and explicit overrides, which win over both.
    fn start_run(
        &self,
        scenario: String,
        lab_id: Option<String>,
        opts: RunOptions,
    ) -> MoxidizeResult<String> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let mut scenario_def = db
            .scenarios
            .get(&scenario)
            .ok_or_else(|| MoxidizeError::NotFound("not found".to_string()))?
            .clone();
        if let Some(name) = &opts.display_name {
            scenario_def.name = name.clone();
        }
        let lab_id_str = lab_id.as_deref();
        if lab_id_str.is_some() && scenario_def.get_laboratory(lab_id_str.unwrap()).is_none() {
            return Err(MoxidizeError::Other(format!(
                "Laboratory '{}' not found in scenario '{}'",
                lab_id_str.unwrap(),
                scenario
            )));
        }
        let applied = self.apply_run_values(&mut scenario_def, lab_id_str, &opts)?;
        let undefined = crate::domains::scenario::unknown_custom_actions(&scenario_def);
        if !undefined.is_empty() {
            return Err(MoxidizeError::InvalidInput(format!(
                "Scenario '{}' uses actions it does not define: {}. Declare them under `actions:` or fix the name.",
                scenario_def.name,
                undefined.join(", ")
            )));
        }

        // H6: Validate that every required lab slot has at least one connected agent.
        if let Some(lab) = scenario_def.get_laboratory(lab_id_str.unwrap_or("")) {
            for slot in lab.agents.iter().filter(|s| s.required) {
                let any_match = db
                    .agents
                    .values()
                    .any(|agent| matching::matches_agent_slot(agent, slot));
                if !any_match {
                    let slot_desc = format!(
                        "role={:?}{}{}{}",
                        slot.role,
                        if let Some(os) = &slot.os {
                            format!(" os={:?}", os)
                        } else {
                            String::new()
                        },
                        if let Some(arch) = &slot.arch {
                            format!(" arch={:?}", arch)
                        } else {
                            String::new()
                        },
                        if !slot.tags.is_empty() {
                            format!(" tags=[{}]", slot.tags.join(","))
                        } else {
                            String::new()
                        },
                    );
                    return Err(MoxidizeError::InvalidInput(format!(
                        "No connected agent satisfies required lab slot: {}",
                        slot_desc
                    )));
                }
            }
        }

        // M5: Validate required action parameters against the merged (scenario + lab) param set.
        let merged_params = scenario_def
            .merge_parameters_with_lab(scenario_def.get_laboratory(lab_id_str.unwrap_or("")));
        crate::domains::scenario::validate_scenario(&scenario_def, &merged_params)?;

        // Fail now, naming the file, instead of after the agent's first download.
        if let Some(dir) = &self.workspace_dir {
            let lab_files = scenario_def
                .get_laboratory(lab_id_str.unwrap_or(""))
                .map(|l| l.files.clone())
                .unwrap_or_default();
            let oses: Vec<Os> = db
                .agents
                .values()
                .filter(|a| a.role.is_executor())
                .map(|a| a.os.clone())
                .collect();
            let variables = scenario_def
                .merge_variables_with_lab(scenario_def.get_laboratory(lab_id_str.unwrap_or("")));
            let missing = crate::domains::scenario::missing_files(
                &scenario_def,
                &merged_params,
                &variables,
                &lab_files,
                &oses,
                |name| crate::paths::find_in_workspace(dir, name).is_some(),
            );
            if !missing.is_empty() {
                return Err(MoxidizeError::InvalidInput(format!(
                    "Scenario '{}' cannot start, upload these files first:\n{}",
                    scenario_def.name,
                    missing.join("\n")
                )));
            }
        }

        let run_id = format!(
            "run-{}-{}-{}",
            scenario,
            lab_id.as_deref().unwrap_or("default"),
            now_milliseconds()
        );
        let calculated = matching::build_calculated_scenario(&scenario_def, &db.agents, lab_id_str);

        let pending_build_names: Vec<String> =
            scenario_def.builds.iter().map(|b| b.name.clone()).collect();
        for build in &scenario_def.builds {
            db.pending_builds.push(Self::build_task_from_config(build));
        }

        // M1: pre-build dispatch queue so active scene/phase lookup is O(1).
        // Server-evaluated expectations are included: a phase waits for them.
        let pending_queue: std::collections::BTreeSet<(u32, u32, u32)> = calculated
            .tasks
            .iter()
            .map(|t| (t.scene_id, t.phase_index, t.id))
            .collect();

        db.runs.insert(
            run_id.clone(),
            ActiveRun {
                run_id: run_id.clone(),
                trace_id: crate::utils::generate_trace_id(),
                scenario: calculated,
                active_trigger_run: None,
                pending_build_names,
                created_at: now_milliseconds(),
                pending_queue,
                profiles: applied.profiles,
                profile_values: applied.values,
                log_start: self
                    .log_dir
                    .as_deref()
                    .map(archive::log_sizes)
                    .unwrap_or_default(),
                ..Default::default()
            },
        );
        db.save();
        Ok(run_id)
    }
}

impl ServerServices for ProductionService {
    fn backup_db(&self, location: &str) -> MoxidizeResult<()> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let path = db
            .save_as(location)
            .map_err(|e| MoxidizeError::Io(format!("cannot write the backup: {e}")))?;
        log::info!("Database backed up to {}", path.display());
        Ok(())
    }

    fn register_new_agent(&self, mut info: ConnectAgent) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let is_reconnect = db.registered_agents.contains_key(&info.id);
        if !is_reconnect && info.role.is_executor() {
            if let Some(inferred_role) = matching::resolve_role_from_hostname(&info.hostname) {
                info.role = inferred_role;
            }
        }
        if let Some(role_config) = matching::resolve_role_runtime_config(&info.role) {
            matching::apply_role_runtime_config_to_agent(&mut info, &role_config);
        }
        if info.role.is_executor() {
            Self::reserve_pending_spawn_for_tester(&mut db, &info);
        }

        if is_reconnect {
            let restored_runs: BTreeSet<String> = db
                .runs
                .iter()
                .filter_map(|(run_id, run)| {
                    let has_reservation =
                        run.reserved_tasks.values().any(|owner| owner == &info.id);
                    if has_reservation {
                        Some(run_id.clone())
                    } else {
                        None
                    }
                })
                .collect();
            if !restored_runs.is_empty() {
                log::info!(
                    "Agent {} reconnected — restoring {} run(s)",
                    info.id,
                    restored_runs.len()
                );
                db.agent_runs.insert(info.id.clone(), restored_runs);
            }
        } else if !info.hostname.is_empty() {
            // A machine can re-enroll under a brand new agent id after actions like
            // Uninstall reset its identity (e.g. a wiped machine-id/token). If a
            // previous identity for this same hostname is still holding task
            // reservations, hand them over — otherwise those tasks are reserved to
            // an id that will never reconnect, and the scenario queue is stuck
            // forever waiting on them (see `get_task_from_run`'s ownership filter).
            let previous_ids: Vec<String> = db
                .registered_agents
                .iter()
                .filter(|(id, a)| id.as_str() != info.id && a.hostname == info.hostname)
                .map(|(id, _)| id.clone())
                .collect();
            if !previous_ids.is_empty() {
                let mut adopted_runs: BTreeSet<String> = BTreeSet::new();
                for (run_id, run) in db.runs.iter_mut() {
                    let mut adopted = false;
                    for owner in run.reserved_tasks.values_mut() {
                        if previous_ids.contains(owner) {
                            *owner = info.id.clone();
                            adopted = true;
                        }
                    }
                    // Scene/phase bindings also pin a task's binding_key to whichever
                    // agent id first claimed it — carry those over too, or the new
                    // identity will fail `task_binding_allows_agent` and the task
                    // will be filtered out despite the reservation now matching.
                    for bound_agent in run.scene_agents.values_mut() {
                        if previous_ids.contains(bound_agent) {
                            *bound_agent = info.id.clone();
                            adopted = true;
                        }
                    }
                    if adopted {
                        adopted_runs.insert(run_id.clone());
                    }
                }
                if !adopted_runs.is_empty() {
                    log::info!(
                        "Agent {} (hostname '{}') adopted {} run(s)' reservations from previous identity/identities {:?}",
                        info.id, info.hostname, adopted_runs.len(), previous_ids
                    );
                    db.agent_runs
                        .entry(info.id.clone())
                        .or_default()
                        .extend(adopted_runs);
                }
            }
        }

        db.registered_agents.insert(info.id.clone(), info.clone());
        db.agents.insert(info.id.clone(), info);
        db.save();
    }

    fn get_agent_role_config(&self, id: &str) -> Option<RoleRuntimeConfig> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let agent = db.agents.get(id)?;
        matching::resolve_role_runtime_config(&agent.role)
    }

    fn unregister_agent(&self, id: &str) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agents.remove(id);
        db.agent_runs.remove(id);
    }

    fn remove_agent(&self, id: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        if !db.registered_agents.contains_key(id) && !db.agents.contains_key(id) {
            return Err(MoxidizeError::NotFound("resource not found".to_string()));
        }

        db.registered_agents.remove(id);
        db.agents.remove(id);
        db.agent_runs.remove(id);
        db.software_versions.remove(id);
        db.last_version_report.remove(id);
        lifecycle::clear_agent_run_bindings(&mut db, id);

        Ok(())
    }

    fn update_agent_task(&self, _task: AgentTask) {}

    fn total_tasks_in_run(&self, run_id: &str) -> u32 {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.runs
            .get(run_id)
            .map(|r| r.scenario.tasks.len() as u32)
            .unwrap_or(u32::MAX)
            .saturating_sub(1)
    }

    #[tracing::instrument(skip(self), fields(agent_id = agent))]
    fn get_next_task_for_agent(&self, agent: &str) -> Option<AgentTask> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let requesting_agent = db.agents.get(agent)?.clone();
        if requesting_agent.role.is_builder() {
            return None;
        }

        if requesting_agent.role == AgentRole::VmSpawner {
            // Fail any pending spawns whose timeout has elapsed before we look for new work.
            lifecycle::expire_pending_spawns(&mut db);
            // L3: Sort runs by priority descending so higher-priority runs get VMs first.
            let mut run_ids: Vec<String> = db.runs.keys().cloned().collect();
            run_ids.sort_by(|a, b| {
                let a_pri = db.runs.get(a).map(|r| r.priority).unwrap_or(0);
                let b_pri = db.runs.get(b).map(|r| r.priority).unwrap_or(0);
                b_pri.cmp(&a_pri)
            });
            for run_id in run_ids {
                if let Some(mut spawn_task) =
                    self.maybe_spawn_for_waiting_task(&mut db, &run_id, &requesting_agent)
                {
                    spawn_task.agent = agent.to_string();
                    db.agent_runs
                        .entry(agent.to_string())
                        .or_default()
                        .insert(run_id);
                    return Some(spawn_task);
                }
            }
            return None;
        }

        // Activate any pending triggered runs before looking for tasks.
        triggers::maybe_activate_next_triggered_scenario(
            &mut db,
            self.log_dir.as_deref(),
            &self.profiles.read().unwrap_or_else(|p| p.into_inner()),
        );
        let active_runs = db.agent_runs.get(agent).cloned().unwrap_or_default();
        let mut all_run_ids: Vec<String> = db.runs.keys().cloned().collect();
        all_run_ids.sort_by(|a, b| {
            let a_active = active_runs.contains(a);
            let b_active = active_runs.contains(b);
            let a_pri = db.runs.get(a).map(|r| r.priority).unwrap_or(0);
            let b_pri = db.runs.get(b).map(|r| r.priority).unwrap_or(0);
            b_active.cmp(&a_active).then(b_pri.cmp(&a_pri))
        });

        for run_id in &all_run_ids {
            if db
                .runs
                .get(run_id.as_str())
                .is_some_and(|r| !r.pending_build_names.is_empty())
            {
                continue;
            }
            if let Some(mut task) = Self::get_task_from_run(&db, run_id, &requesting_agent) {
                task.agent = agent.to_string();
                let rid = run_id.clone();
                db.agent_runs
                    .entry(agent.to_string())
                    .or_default()
                    .insert(rid.clone());
                // Always attach scenario_context rather than only on the "first" task for
                // this run: reservation (above) can be recorded even if the WebSocket drops
                // before the agent durably applies the context, and a reconnect's run-restore
                // logic would otherwise treat the run as already seen and never resend it.
                let scenario_context = db.runs.get(&rid).map(|run| {
                    let lab = run.scenario.lab.as_ref();
                    moxidize_core::tasks::TaskScenarioContext {
                        parameters: run.scenario.scenario.merge_parameters_with_lab(lab),
                        variables: run.scenario.scenario.merge_variables_with_lab(lab),
                        custom_actions: run.scenario.scenario.actions.clone(),
                    }
                });
                task.scenario_context = scenario_context;
                if let Some(run) = db.runs.get_mut(&rid) {
                    if task.required_role.is_executor() {
                        matching::bind_task_to_agent(run, &task, agent);
                    }
                    run.reserved_tasks.insert(task.id, agent.to_string());
                    if let Some(t) = run.scenario.tasks.iter_mut().find(|t| t.id == task.id) {
                        if t.state == TaskState::Pending {
                            t.state = TaskState::Dispatched;
                        }
                    }
                    run.pending_spawns.remove(&task.id);
                }
                return Some(task);
            }
            if active_runs.contains(run_id) {
                db.agent_runs
                    .entry(agent.to_string())
                    .or_default()
                    .remove(run_id);
            }
        }
        None
    }

    fn upload_artifact(&self, name: &str, _location: &str) {
        let url = format!("/_agent/file/{}", name);
        self.record_artifact(name, &url);
    }

    fn record_artifact(&self, name: &str, url: &str) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.available_artifacts.insert(
            name.to_string(),
            crate::repository::memory::ArtifactEntry {
                name: name.to_string(),
                url: url.to_string(),
                created_at: now_milliseconds(),
            },
        );
        log::info!("Recorded artifact '{}' at {}", name, url);
    }

    fn agent_log(&self, agent: String, file: String, log: String) {
        log::info!("{agent} - {file} - {log}");
    }

    fn execute_testing_scenario(&self, scenario: String) -> MoxidizeResult<String> {
        self.start_scenario_with_lab(scenario, None)
    }

    fn start_scenario_with_lab(
        &self,
        scenario: String,
        lab_id: Option<String>,
    ) -> MoxidizeResult<String> {
        self.start_run(scenario, lab_id, RunOptions::default())
    }

    fn start_scenario_with_profiles(
        &self,
        scenario: String,
        lab_id: Option<String>,
        profiles: Vec<String>,
    ) -> MoxidizeResult<String> {
        self.start_run(
            scenario,
            lab_id,
            RunOptions {
                profiles,
                ..Default::default()
            },
        )
    }

    fn start_scenario_all_labs(&self, scenario: String) -> MoxidizeResult<Vec<String>> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let scenario_def = db
            .scenarios
            .get(&scenario)
            .ok_or_else(|| MoxidizeError::NotFound("not found".to_string()))?;
        let lab_ids: Vec<String> = scenario_def
            .laboratories
            .iter()
            .map(|l| l.id.clone())
            .collect();
        drop(db);

        let mut run_ids = Vec::new();
        for lab_id in lab_ids {
            let run_id = self.start_scenario_with_lab(scenario.clone(), Some(lab_id))?;
            run_ids.push(run_id);
        }
        Ok(run_ids)
    }

    fn quick_run(&self, config: QuickRunConfig) -> MoxidizeResult<String> {
        if let Some(ref inline) = config.inline_scenario {
            if inline.len() > MAX_INLINE_SCENARIO_BYTES {
                return Err(MoxidizeError::Other(format!(
                    "inline_scenario exceeds {MAX_INLINE_SCENARIO_BYTES} byte limit"
                )));
            }
        }
        if config.parameter_overrides.len() > MAX_OVERRIDE_ENTRIES {
            return Err(MoxidizeError::Other(format!(
                "parameter_overrides: {} entries exceeds limit of {MAX_OVERRIDE_ENTRIES}",
                config.parameter_overrides.len()
            )));
        }
        if config.variable_overrides.len() > MAX_OVERRIDE_ENTRIES {
            return Err(MoxidizeError::Other(format!(
                "variable_overrides: {} entries exceeds limit of {MAX_OVERRIDE_ENTRIES}",
                config.variable_overrides.len()
            )));
        }
        for (k, v) in config
            .parameter_overrides
            .iter()
            .chain(config.variable_overrides.iter())
        {
            if k.len() > MAX_OVERRIDE_VALUE_LEN || v.len() > MAX_OVERRIDE_VALUE_LEN {
                return Err(MoxidizeError::Other(format!(
                    "override key/value exceeds {MAX_OVERRIDE_VALUE_LEN} byte limit"
                )));
            }
        }
        let mut scenario = if let Some(ref inline) = config.inline_scenario {
            parse_inline_scenario(inline)?
        } else if let Some(ref id) = config.scenario_id {
            self.get_testing_scenario(id)
                .or_else(|_| self.get_scenario(id))?
        } else {
            return Err(MoxidizeError::Other(
                "scenario_id or inline_scenario is required".into(),
            ));
        };

        let source_name = scenario.name.clone();
        let transient_name = format!("quickrun-{}", crate::utils::now_milliseconds());
        scenario.name = transient_name.clone();
        let remote_server_url = config.remote_server_url.clone();
        {
            let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            db.scenarios.insert(transient_name.clone(), scenario);
        }
        let run_id = self.start_run(
            transient_name,
            config.lab,
            RunOptions {
                profiles: config.profiles.clone(),
                parameter_overrides: config.parameter_overrides.clone(),
                variable_overrides: config.variable_overrides.clone(),
                display_name: Some(source_name.clone()),
            },
        )?;
        {
            let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            if let Some(run) = db.runs.get_mut(&run_id) {
                run.remote_server_url = remote_server_url;
                run.source_scenario = Some(source_name);
            }
        }
        Ok(run_id)
    }

    fn stop_run(&self, run_id: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        if !db.runs.contains_key(run_id) {
            return Err(MoxidizeError::NotFound("resource not found".to_string()));
        }
        // A stopped run is evidence too: archive it before it leaves memory.
        self.archive_stopped(&mut db, Some(run_id));
        db.runs.remove(run_id);
        for runs in db.agent_runs.values_mut() {
            runs.remove(run_id);
        }
        db.agent_runs.retain(|_, runs| !runs.is_empty());
        db.save();
        Ok(())
    }

    fn run_for_agent(&self, agent_id: &str) -> Option<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        // Only a run still in progress: an agent's old, finished runs stay listed too.
        db.agent_runs
            .get(agent_id)?
            .iter()
            .find(|id| {
                db.runs
                    .get(*id)
                    .is_some_and(|r| r.run_state == crate::repository::memory::RunState::Running)
            })
            .cloned()
    }

    fn set_run_owner(&self, run_id: &str, owner: &str) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(run) = db.runs.get_mut(run_id) {
            run.started_by = Some(owner.to_string());
        }
    }

    fn run_owner(&self, run_id: &str) -> Option<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.runs.get(run_id)?.started_by.clone()
    }

    fn list_runs(&self) -> Vec<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.runs.keys().cloned().collect()
    }

    fn stop_testing_scenario(&self) -> MoxidizeResult<()> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        self.archive_stopped(&mut db, None);
        db.runs.clear();
        db.agent_runs.clear();
        Ok(())
    }

    fn create_testing_scenario(&self, id: String, scenario: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        if db.scenarios.contains_key(&id) {
            return Err(MoxidizeError::Other(format!(
                "Scenario {} alredy exists",
                id
            )));
        }
        let mut scenario_base = self.get_scenario(scenario)?;
        let base_hash = scenario_content_hash(&scenario_base);
        scenario_base.name = id.to_string();
        db.scenario_origins.insert(
            id.clone(),
            ScenarioOrigin {
                base: scenario.to_string(),
                base_hash,
            },
        );
        db.scenarios.insert(id, scenario_base);
        Ok(())
    }

    fn get_testing_scenario(&self, id: &str) -> MoxidizeResult<TestScenario> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        match db.scenarios.get(id) {
            Some(v) => Ok(v.clone()),
            None => Err(MoxidizeError::NotFound("resource not found".to_string())),
        }
    }

    fn get_scenario(&self, id: &str) -> MoxidizeResult<TestScenario> {
        let scenarios = self
            .repo
            .scenarios()
            .read()
            .unwrap_or_else(|p| p.into_inner());
        for scenario in scenarios.iter() {
            if scenario.name == id {
                return Ok(scenario.clone());
            }
        }
        Err(MoxidizeError::NotFound("not found".to_string()))
    }

    fn list_testing_scenarios(&self) -> Vec<TestingScenarioSummary> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.scenarios
            .iter()
            .map(|(id, scenario)| {
                let origin = db.scenario_origins.get(id);
                let (base, status) = match origin {
                    None => (None, ScenarioSyncStatus::NoBase),
                    Some(origin) => {
                        let status = match self.get_scenario(&origin.base) {
                            Err(_) => ScenarioSyncStatus::BaseMissing,
                            Ok(current) => {
                                if scenario_content_hash(&current) == origin.base_hash {
                                    ScenarioSyncStatus::InSync
                                } else {
                                    ScenarioSyncStatus::Diverged
                                }
                            }
                        };
                        (Some(origin.base.clone()), status)
                    }
                };
                TestingScenarioSummary {
                    id: id.clone(),
                    base,
                    status,
                    description: scenario.description.clone(),
                    scene_count: scenario.scenes.len(),
                    laboratory_count: scenario.laboratories.len(),
                }
            })
            .collect()
    }

    fn resync_testing_scenario(&self, id: &str) -> MoxidizeResult<()> {
        let base = {
            let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            if !db.scenarios.contains_key(id) {
                return Err(MoxidizeError::NotFound("resource not found".to_string()));
            }
            match db.scenario_origins.get(id) {
                Some(origin) => origin.base.clone(),
                None => {
                    return Err(MoxidizeError::Other(format!(
                        "Testing scenario {} has no recorded base scenario",
                        id
                    )))
                }
            }
        };
        let mut fresh = self.get_scenario(&base)?;
        let base_hash = scenario_content_hash(&fresh);
        fresh.name = id.to_string();
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.scenarios.insert(id.to_string(), fresh);
        db.scenario_origins
            .insert(id.to_string(), ScenarioOrigin { base, base_hash });
        db.save();
        Ok(())
    }

    fn list_scenarios(&self) -> Vec<ScenarioSummary> {
        self.repo
            .scenarios()
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(ScenarioSummary::from)
            .collect()
    }

    #[tracing::instrument(skip(self, task), fields(agent_id = %task.agent, task_id = task.id, run_id = %task.run_id))]
    fn set_task_as_executed(&self, task: AgentTaskResult) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        Self::record_result(&mut db, task);
    }

    fn observe_exchange(&self, agent: &str, exchange: ObservedExchange) -> Vec<ExpectationResult> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let mut traffic = self.traffic.lock().unwrap_or_else(|p| p.into_inner());
        let now = exchange.ts_ms.max(now_milliseconds());
        traffic.push(agent, exchange);
        server_tasks::evaluate_open_expectations(&mut db, &traffic, now)
    }

    fn remote_server(&self) -> MoxidizeResult<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let run = db
            .runs
            .values()
            .next()
            .ok_or(MoxidizeError::Other("No active run".into()))?;
        if let Some(url) = &run.remote_server_url {
            return Ok(url.clone());
        }
        let rs = match &run.scenario.remote_server {
            Some(v) => v.clone(),
            None => return Err(MoxidizeError::NotFound("resource not found".to_string())),
        };
        Ok(rs)
    }

    fn remote_server_for_agent(&self, agent_id: &str) -> MoxidizeResult<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let run_ids = db.agent_runs.get(agent_id).cloned().unwrap_or_default();
        for run_id in &run_ids {
            if let Some(run) = db.runs.get(run_id) {
                if let Some(url) = &run.remote_server_url {
                    return Ok(url.clone());
                }
                if let Some(url) = &run.scenario.remote_server {
                    return Ok(url.clone());
                }
            }
        }
        Err(MoxidizeError::NotFound(
            "remote_server not configured for this agent's run".to_string(),
        ))
    }

    fn agent_from_ip(&self, ip: &str) -> MoxidizeResult<ConnectAgent> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        for (_, agent) in &db.agents {
            if agent.ip == ip {
                return Ok(agent.clone());
            }
        }
        Err(MoxidizeError::NotFound("resource not found".to_string()))
    }

    fn generate_report(&self, run_id: Option<&str>) -> MoxidizeResult<TestingReport> {
        let live = {
            let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            Self::build_report(&db, run_id)
        };
        match live {
            // A run pruned from memory still has its bundle.
            Err(MoxidizeError::NotFound(_)) => self
                .archived_report(run_id)
                .ok_or_else(|| MoxidizeError::NotFound("not found".to_string())),
            other => other,
        }
    }

    fn list_agents(&self) -> Vec<moxidize_core::api::agent::AgentStatus> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.registered_agents
            .iter()
            .map(|(id, registered)| {
                let connected = db.agents.contains_key(id);
                let agent = db
                    .agents
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| registered.clone());
                moxidize_core::api::agent::AgentStatus {
                    agent,
                    connected,
                    last_seen_ms: db.agent_last_seen.get(id).copied(),
                }
            })
            .collect()
    }

    fn report_agent_versions(
        &self,
        agent: &str,
        report: SoftwareVersionReport,
    ) -> MoxidizeResult<Vec<SoftwareVersion>> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let last_seen_id = db
            .last_version_report
            .get(agent)
            .copied()
            .unwrap_or_default();
        if report.report_id <= last_seen_id {
            return Ok(Vec::new());
        }

        db.last_version_report
            .insert(agent.to_string(), report.report_id);
        let entries = db.software_versions.entry(agent.to_string()).or_default();
        let mut accepted = Vec::new();
        for mut version in report.versions.into_iter().take(MAX_VERSIONS_PER_REPORT) {
            version.software = version.software.trim().to_ascii_lowercase();
            version.version = version.version.trim().to_string();
            if version.software.is_empty() || version.version.is_empty() {
                continue;
            }
            entries.insert(version.software.clone(), version.clone());
            accepted.push(version);
        }
        triggers::evaluate_version_triggers(&mut db, &accepted);
        Ok(accepted)
    }

    fn next_build_task_for_agent(&self, agent_id: &str) -> Option<BuildTask> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let agent = db.agents.get(agent_id)?.clone();
        if !agent.role.is_builder() {
            return None;
        }
        let agent_command_names: Vec<String> = agent
            .capabilities
            .build_commands
            .iter()
            .map(|c| c.name.clone())
            .collect();
        let agent_tags: &[String] = &agent.tags;
        let idx = db.pending_builds.iter().position(|task| {
            task.tags.is_empty()
                || task.tags.iter().all(|t| agent_tags.contains(t))
                || agent_command_names.contains(&task.build_command)
        })?;
        Some(db.pending_builds.remove(idx))
    }

    fn register_build_result(&self, result: BuildResult) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        if result.success {
            if let Some(url) = &result.artifact_url {
                db.available_artifacts.insert(
                    result.name.clone(),
                    crate::repository::memory::ArtifactEntry {
                        name: result.name.clone(),
                        url: url.clone(),
                        created_at: crate::utils::now_milliseconds(),
                    },
                );
            }
        }
        for run in db.runs.values_mut() {
            run.pending_build_names.retain(|n| n != &result.name);
        }
    }

    fn is_builder_agent(&self, agent_id: &str) -> bool {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agents.get(agent_id).is_some_and(|a| a.role.is_builder())
    }

    fn record_agent_heartbeat(&self, agent_id: &str) {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agent_last_seen
            .insert(agent_id.to_string(), crate::utils::now_milliseconds());
    }

    fn reload_file_scenarios(&self) -> MoxidizeResult<moxidize_core::api::ReloadOutcome> {
        let env = |k: &str| std::env::var(k).ok();
        let dir = crate::config::resolve_scenarios_dir(&env);
        let mut outcome = self.reload_scenarios_from(&dir);
        let (profiles_loaded, profile_errors) =
            self.reload_profiles_from(&crate::config::resolve_profiles_dir(&env));
        outcome.profiles_loaded = profiles_loaded;
        outcome.profile_errors = profile_errors;
        Ok(outcome)
    }

    fn list_profiles(&self) -> Vec<moxidize_core::api::ProfileSummary> {
        use moxidize_core::profile::OsBuckets;
        self.profiles
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(name, p)| moxidize_core::api::ProfileSummary {
                name: name.clone(),
                description: p.description.clone(),
                extends: p.extends.clone(),
                variables: crate::domains::scenario::mask_secret_values(p.text_variables()),
                parameters: p
                    .parameters
                    .buckets()
                    .iter()
                    .flat_map(|b| b.keys().cloned())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            })
            .collect()
    }

    fn update_vm_pool(&self, spawner_id: &str, report: moxidize_core::api::agent::VmStatusReport) {
        let used = report.active_vms.len() as u32;
        let max_capacity = report.max_capacity;
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let state = db.vm_pool.entry(spawner_id.to_string()).or_default();
        state.spawner_id = spawner_id.to_string();
        state.max_capacity = max_capacity;
        state.active_vms = report.active_vms;
        if let Some(agent) = db.agents.get_mut(spawner_id) {
            agent.capabilities.max_concurrent_vms = max_capacity;
            agent.capabilities.available_capacity = max_capacity.saturating_sub(used);
        }
    }

    fn next_deprovision_for_spawner(
        &self,
        spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmDeprovisionRequest> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let vm_id = db
            .pending_deprovisions
            .get_mut(spawner_id)
            .and_then(|q| q.pop_front())?;
        Some(moxidize_core::api::agent::VmDeprovisionRequest { vm_id })
    }

    fn next_restore_for_spawner(
        &self,
        spawner_id: &str,
    ) -> Option<moxidize_core::api::agent::VmRestoreRequest> {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.pending_restores
            .get_mut(spawner_id)
            .and_then(|q| q.pop_front())
    }

    fn is_vm_spawner(&self, agent_id: &str) -> bool {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agents
            .get(agent_id)
            .map(|a| a.role == moxidize_core::api::agent::AgentRole::VmSpawner)
            .unwrap_or(false)
    }

    fn list_agent_info(&self) -> Vec<moxidize_core::api::agent::ConnectAgent> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agents.values().cloned().collect()
    }

    fn get_run_tasks(&self, run_id: &str) -> Option<super::RunTasksResponse> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let run = db.runs.get(run_id)?;
        let mut tasks = Vec::with_capacity(run.scenario.tasks.len());
        for task in &run.scenario.tasks {
            let action_str: &str = (&task.action).into();
            let scene_name = run
                .scenario
                .scenes
                .get(&task.scene_id)
                .cloned()
                .unwrap_or_default();
            let mut results = Vec::new();
            for (agent_id, agent_state) in &run.state {
                if let Some(result) = agent_state.results.get(&task.id) {
                    let hostname = db
                        .agents
                        .get(agent_id.as_str())
                        .map(|a| a.hostname.clone())
                        .unwrap_or_default();
                    let (status, error) = match &result.result {
                        Ok(_) => ("pass".to_string(), None),
                        Err(e) => ("fail".to_string(), Some(e.to_string())),
                    };
                    let duration = if result.start > 0 && result.end > 0 {
                        Some(result.end - result.start)
                    } else {
                        None
                    };
                    results.push(moxidize_core::api::TaskAgentResult {
                        agent: agent_id.clone(),
                        hostname,
                        status,
                        error,
                        start_ms: if result.start > 0 {
                            Some(result.start)
                        } else {
                            None
                        },
                        end_ms: if result.end > 0 {
                            Some(result.end)
                        } else {
                            None
                        },
                        duration_ms: duration,
                    });
                }
            }
            let task_state = if results.is_empty() {
                if run.reserved_tasks.contains_key(&task.id) {
                    "dispatched"
                } else {
                    "pending"
                }
            } else if results.iter().any(|r| r.status == "fail") {
                "fail"
            } else {
                "pass"
            };
            tasks.push(super::TaskDetail {
                id: task.id,
                scene_id: task.scene_id,
                scene_name,
                phase_index: task.phase_index,
                action: action_str.to_string(),
                critical: task.critical,
                is_preparation: task.preparation,
                state: task_state.to_string(),
                results,
            });
        }
        Some(super::RunTasksResponse {
            run_id: run_id.to_string(),
            scenario: run.scenario.name.clone(),
            run_state: run.run_state.clone(),
            tasks,
        })
    }

    fn get_run_summary(&self, run_id: &str) -> Option<super::RunSummary> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let run = db.runs.get(run_id)?;
        Some(build_run_summary(run_id, run))
    }

    fn list_run_summaries(&self) -> Vec<super::RunSummary> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.runs
            .iter()
            .map(|(run_id, run)| build_run_summary(run_id, run))
            .collect()
    }

    fn agent_has_reserved_task(&self, agent_id: &str) -> bool {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.runs
            .values()
            .any(|run| run.reserved_tasks.values().any(|owner| owner == agent_id))
    }

    fn get_idle_executor_agent_ids(&self) -> Vec<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let busy: std::collections::BTreeSet<&str> = db
            .runs
            .values()
            .flat_map(|run| run.reserved_tasks.values().map(|s| s.as_str()))
            .collect();
        db.agents
            .iter()
            .filter(|(id, agent)| agent.role.is_executor() && !busy.contains(id.as_str()))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn db_snapshot(&self) -> crate::repository::memory::Database {
        self.repo
            .db()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

fn parse_inline_scenario(inline: &str) -> MoxidizeResult<TestScenario> {
    if !inline.contains('\n') && inline.contains(',') {
        let phases: Vec<moxidize_core::scenario::TestPhase> = inline
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| -> MoxidizeResult<TestActionType> {
                serde_yaml::from_str(s)
                    .map_err(|_| MoxidizeError::Other(format!("unknown action: {s}")))
            })
            .collect::<MoxidizeResult<Vec<TestActionType>>>()?
            .into_iter()
            .map(moxidize_core::scenario::TestPhase::from)
            .collect();
        return Ok(TestScenario {
            name: "inline".into(),
            scenes: vec![TestScene {
                name: "scene-1".into(),
                phases,
                ..Default::default()
            }],
            scene_preparation: moxidize_core::scenario::ScenePreparation {
                cleanup: ScenePreparationActions::default(),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    serde_yaml::from_str(inline)
        .map_err(|e| MoxidizeError::Other(format!("invalid inline YAML: {e}")))
}

#[cfg(test)]
mod tst {
    use std::sync::{Arc, Mutex};

    use moxidize_core::{
        action::TestActionType,
        api::agent::{
            ActiveVm, AgentCapabilities, AgentRole, Arch, ConnectAgent, Os, RoleRuntimeConfig,
            SoftwareVersion, SoftwareVersionReport, VmRestoreRequest, VmSpawnTemplateConfig,
            VmStatus, VmTemplate,
        },
        err::MoxidizeError,
        parameters::{TestParameter, TestParameters},
        scenario::{LaboratoryAgentSlot, LaboratoryConfig, SceneExecutionStrategy, TestScenario},
        tasks::{AgentTask, AgentTaskResult, TaskState},
    };

    use crate::{
        domains::scenario::CalculatedScenario,
        repository::memory::{ActiveRun, Database, VmSpawnerState},
    };

    use super::{ProductionService, ServerServices};

    const TEST_RUN_ID: &str = "test-run";

    // A current-thread Tokio runtime kept alive for the duration of each test thread.
    // ProductionService::new() calls tokio::spawn; without an active runtime it panics.
    thread_local! {
        static TEST_RT: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
    }

    fn mk_service(tasks: Vec<AgentTask>) -> ProductionService {
        TEST_RT.with(|rt| {
            let _guard = rt.enter();
            let db = Arc::new(Mutex::new(Database::default()));
            {
                let mut db_guard = db.lock().unwrap();
                db_guard.runs.insert(
                    TEST_RUN_ID.to_string(),
                    ActiveRun {
                        run_id: TEST_RUN_ID.to_string(),
                        scenario: CalculatedScenario {
                            name: "test".into(),
                            remote_server: None,
                            scenes: Default::default(),
                            tasks,
                            scenario: TestScenario::default(),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
            }
            let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
            ProductionService::new(crate::repository::memory::MemoryRepository::new(
                &db, &scenarios,
            ))
        })
    }

    fn mk_task(id: u32, requires_fresh_machine: bool) -> AgentTask {
        AgentTask {
            id,
            run_id: TEST_RUN_ID.to_string(),
            trace_id: String::new(),
            scene_id: 0,
            phase_index: 0,
            agent: String::new(),
            limit: 1000,
            preparation: false,
            required_role: AgentRole::RunExecutor,
            required_os: Some(Os::Windows),
            required_agent_id: None,
            binding_key: "scene:0".into(),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine,
            critical: false,
            ignore_failure: false,
            action: TestActionType::Install,
            parameters: TestParameters::new(),
            scenario_context: None,
            state: TaskState::Pending,
        }
    }

    #[test]
    fn should_not_assign_fresh_machine_task_without_reservation() {
        let service = mk_service(vec![mk_task(1, true)]);
        service.register_new_agent(ConnectAgent {
            id: "tester-1".into(),
            hostname: "tester-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        assert!(service.get_next_task_for_agent("tester-1").is_none());
    }

    #[test]
    fn should_adopt_reservation_from_same_hostname_on_reenroll() {
        // Regression test: an Uninstall-then-reinstall cycle can wipe the agent's
        // stable id, causing it to self-enroll as a brand new agent. Without
        // reservation adoption, the task it was mid-executing stays reserved to
        // the old (now-dead) id forever, and the scenario queue is stuck.
        let service = mk_service(vec![mk_task(1, false)]);
        service.register_new_agent(ConnectAgent {
            id: "old-machine-id".into(),
            hostname: "workstation-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        // Original identity picks up and gets reserved the only task.
        let task = service.get_next_task_for_agent("old-machine-id");
        assert!(task.is_some());

        // Machine reinstalls, wiping its identity, and reconnects under a new id
        // with the same hostname — it should adopt the orphaned reservation.
        service.register_new_agent(ConnectAgent {
            id: "new-machine-id".into(),
            hostname: "workstation-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        let redispatched = service.get_next_task_for_agent("new-machine-id");
        assert!(
            redispatched.is_some(),
            "new identity should be able to pick up the task orphaned by the old identity"
        );
        assert_eq!(redispatched.unwrap().id, 1);
    }

    #[test]
    fn should_not_assign_task_to_agent_not_matching_lab_slot() {
        use std::collections::BTreeMap;
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario = TestScenario::default();
            let lab = LaboratoryConfig {
                id: "prod".into(),
                agents: vec![LaboratoryAgentSlot {
                    role: AgentRole::RunExecutor,
                    os: Some(Os::Windows),
                    tags: vec!["prod".into()],
                    ..Default::default()
                }],
                ..Default::default()
            };
            let calc =
                crate::domains::scenario::CalculatedScenario::from_scenario(&scenario, Some(&lab));
            db_guard.runs.insert(
                TEST_RUN_ID.into(),
                ActiveRun {
                    run_id: TEST_RUN_ID.into(),
                    scenario: calc,
                    ..Default::default()
                },
            );
            let mut run = db_guard.runs.get_mut(TEST_RUN_ID).unwrap();
            run.scenario.tasks.push(AgentTask {
                id: 1,
                run_id: TEST_RUN_ID.into(),
                trace_id: String::new(),
                scene_id: 0,
                phase_index: 0,
                agent: String::new(),
                limit: 1000,
                preparation: false,
                required_role: AgentRole::RunExecutor,
                required_os: Some(Os::Windows),
                required_agent_id: None,
                binding_key: "scene:0".into(),
                execution_strategy: SceneExecutionStrategy::Singleton,
                target_environments: Vec::new(),
                requires_fresh_machine: false,
                critical: false,
                ignore_failure: false,
                action: TestActionType::Install,
                parameters: TestParameters::new(),
                scenario_context: None,
                state: TaskState::Pending,
            });
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = crate::services::production::ProductionService::new(
            crate::repository::memory::MemoryRepository::new(&db, &scenarios),
        );

        service.register_new_agent(ConnectAgent {
            id: "untagged".into(),
            hostname: "untagged".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        assert!(service.get_next_task_for_agent("untagged").is_none());

        service.register_new_agent(ConnectAgent {
            id: "prod-agent".into(),
            hostname: "prod-agent".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.2".into(),
            os_version: String::new(),
            tags: vec!["prod".into()],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        assert!(service.get_next_task_for_agent("prod-agent").is_some());
    }

    #[test]
    fn should_start_run_with_lab_context() {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario: TestScenario = serde_yaml::from_str(
                r#"
name: lab-run-test
description: test
variables: {}
parameters:
  version: "1.0"
actions: []
files: []
scene_preparation: {}
scenes: []
laboratories:
  - id: staging
    overrides:
      version: "2.0"
"#,
            )
            .unwrap();
            db_guard.scenarios.insert(scenario.name.clone(), scenario);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = crate::services::production::ProductionService::new(
            crate::repository::memory::MemoryRepository::new(&db, &scenarios),
        );

        let run_id = service
            .start_scenario_with_lab("lab-run-test".into(), Some("staging".into()))
            .unwrap();
        let db_guard = db.lock().unwrap();
        let run = db_guard.runs.get(&run_id).unwrap();
        assert_eq!(run.scenario.lab_id, Some("staging".into()));
        assert!(run.scenario.lab.is_some());
    }

    #[test]
    fn should_start_run_without_lab_for_backward_compat() {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario: TestScenario = serde_yaml::from_str(
                r#"
name: no-lab-test
description: test
variables: {}
parameters: {}
actions: []
files: []
scene_preparation: {}
scenes: []
"#,
            )
            .unwrap();
            db_guard.scenarios.insert(scenario.name.clone(), scenario);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = crate::services::production::ProductionService::new(
            crate::repository::memory::MemoryRepository::new(&db, &scenarios),
        );

        let run_id = service
            .start_scenario_with_lab("no-lab-test".into(), None)
            .unwrap();
        let db_guard = db.lock().unwrap();
        let run = db_guard.runs.get(&run_id).unwrap();
        assert_eq!(run.scenario.lab_id, None);
        assert!(run.scenario.lab.is_none());
    }

    #[test]
    fn vm_spawner_receives_spawn_task_when_fresh_machine_needed() {
        let service = mk_service(vec![mk_task(2, true)]);
        service.register_new_agent(ConnectAgent {
            id: "spawner-1".into(),
            hostname: "spawner-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::VmSpawner,
            capabilities: AgentCapabilities {
                vm_templates: vec![VmTemplate {
                    id: "win-template".into(),
                    os: Os::Windows,
                    tags: Vec::new(),
                }],
                ..Default::default()
            },
        });

        let task = service.get_next_task_for_agent("spawner-1").unwrap();
        assert_eq!(task.action, TestActionType::SpawnVm);
        assert_eq!(task.required_role, AgentRole::VmSpawner);
    }

    #[test]
    fn should_pop_queued_restore_request_for_spawner() {
        let service = mk_service(vec![]);
        {
            let mut db = service.repo.db().lock().unwrap();
            db.pending_restores
                .entry("spawner-1".to_string())
                .or_default()
                .push_back(VmRestoreRequest {
                    vm_id: "vm-1".into(),
                    snapshot_name: "base".into(),
                });
        }

        let first = service.next_restore_for_spawner("spawner-1");
        assert!(matches!(
            first,
            Some(VmRestoreRequest { ref vm_id, ref snapshot_name })
                if vm_id == "vm-1" && snapshot_name == "base"
        ));

        let second = service.next_restore_for_spawner("spawner-1");
        assert!(second.is_none());
    }

    // ROLE_DEFAULT_CONFIGS is process-wide state read by
    // matching::resolve_role_runtime_config; cargo runs this file's tests on
    // separate threads by default, so any test touching it must hold this
    // lock for its whole body (same pattern as agent/src/auth.rs's env tests).
    static ROLE_CONFIG_ENV_LOCK: Mutex<()> = Mutex::new(());

    fn with_vm_spawner_role_config<T>(f: impl FnOnce() -> T) -> T {
        let _guard = ROLE_CONFIG_ENV_LOCK.lock().unwrap();
        let configs = vec![RoleRuntimeConfig {
            role: AgentRole::VmSpawner,
            vm_spawn_templates: vec![
                VmSpawnTemplateConfig {
                    id: "win-template-with-snapshot".into(),
                    os: Os::Windows,
                    command: "spawn.ps1".into(),
                    tags: Vec::new(),
                    base_snapshot: Some("golden".into()),
                },
                VmSpawnTemplateConfig {
                    id: "win-template-no-snapshot".into(),
                    os: Os::Windows,
                    command: "spawn.ps1".into(),
                    tags: Vec::new(),
                    base_snapshot: None,
                },
            ],
            build_commands: Vec::new(),
        }];
        std::env::set_var(
            "ROLE_DEFAULT_CONFIGS",
            serde_json::to_string(&configs).unwrap(),
        );
        let result = f();
        std::env::remove_var("ROLE_DEFAULT_CONFIGS");
        result
    }

    fn mk_vm_spawner_service_with_freeable_vm(template_id: &str) -> ProductionService {
        let service = mk_service(vec![mk_task(20, false)]);
        service.register_new_agent(ConnectAgent {
            id: "spawner-1".into(),
            hostname: "spawner-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::VmSpawner,
            capabilities: AgentCapabilities::default(),
        });
        {
            let mut db = service.repo.db().lock().unwrap();
            db.vm_pool.insert(
                "spawner-1".to_string(),
                VmSpawnerState {
                    spawner_id: "spawner-1".into(),
                    max_capacity: 1,
                    active_vms: vec![ActiveVm {
                        vm_id: "vm-1".into(),
                        template_id: template_id.into(),
                        agent_id: Some(TEST_RUN_ID.to_string()),
                        status: VmStatus::Ready,
                    }],
                },
            );
            db.runs
                .get_mut(TEST_RUN_ID)
                .unwrap()
                .reserved_tasks
                .insert(20, "tester-1".into());
        }
        service
    }

    #[test]
    fn should_queue_restore_not_deprovision_when_template_has_base_snapshot() {
        with_vm_spawner_role_config(|| {
            let service = mk_vm_spawner_service_with_freeable_vm("win-template-with-snapshot");
            service.set_task_as_executed(AgentTaskResult {
                id: 20,
                run_id: TEST_RUN_ID.to_string(),
                scene_id: 0,
                phase_index: 0,
                agent: "tester-1".into(),
                start: 0,
                end: 1,
                limit: 1000,
                action: TestActionType::Wait,
                parameters: TestParameters::new(),
                result: Ok(()),
            });

            let db = service.repo.db().lock().unwrap();
            let restores = db
                .pending_restores
                .get("spawner-1")
                .cloned()
                .unwrap_or_default();
            assert_eq!(restores.len(), 1);
            assert_eq!(restores[0].vm_id, "vm-1");
            assert_eq!(restores[0].snapshot_name, "golden");
            assert!(db
                .pending_deprovisions
                .get("spawner-1")
                .map(|q| q.is_empty())
                .unwrap_or(true));
        });
    }

    #[test]
    fn should_still_queue_deprovision_when_template_has_no_base_snapshot() {
        with_vm_spawner_role_config(|| {
            let service = mk_vm_spawner_service_with_freeable_vm("win-template-no-snapshot");
            service.set_task_as_executed(AgentTaskResult {
                id: 20,
                run_id: TEST_RUN_ID.to_string(),
                scene_id: 0,
                phase_index: 0,
                agent: "tester-1".into(),
                start: 0,
                end: 1,
                limit: 1000,
                action: TestActionType::Wait,
                parameters: TestParameters::new(),
                result: Ok(()),
            });

            let db = service.repo.db().lock().unwrap();
            let deprovisions = db
                .pending_deprovisions
                .get("spawner-1")
                .cloned()
                .unwrap_or_default();
            assert_eq!(deprovisions.len(), 1);
            assert_eq!(deprovisions[0], "vm-1");
            assert!(db
                .pending_restores
                .get("spawner-1")
                .map(|q| q.is_empty())
                .unwrap_or(true));
        });
    }

    #[test]
    fn should_reserve_pending_spawn_task_for_new_tester() {
        let service = mk_service(vec![mk_task(3, true)]);
        {
            let mut db = service.repo.db().lock().unwrap();
            db.runs.get_mut(TEST_RUN_ID).unwrap().pending_spawns.insert(
                3,
                crate::repository::memory::PendingSpawnRequest {
                    task_id: 3,
                    spawn_task_id: 1_000_000_003,
                    spawner_id: "spawner-1".into(),
                    template_id: "win-template".into(),
                    required_os: Some(Os::Windows),
                    created_at: 0,
                },
            );
        }

        service.register_new_agent(ConnectAgent {
            id: "tester-new".into(),
            hostname: "tester-new".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        let db = service.repo.db().lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        assert_eq!(
            run.reserved_tasks.get(&3).map(|v| v.as_str()),
            Some("tester-new")
        );
        assert!(!run.pending_spawns.contains_key(&3));
    }

    #[test]
    fn should_fail_task_when_pending_spawn_times_out() {
        let service = mk_service(vec![mk_task(4, true)]);
        {
            let mut db = service.repo.db().lock().unwrap();
            db.runs.get_mut(TEST_RUN_ID).unwrap().pending_spawns.insert(
                4,
                crate::repository::memory::PendingSpawnRequest {
                    task_id: 4,
                    spawn_task_id: 1_000_000_004,
                    spawner_id: "spawner-1".into(),
                    template_id: "win-template".into(),
                    required_os: Some(Os::Windows),
                    created_at: 0,
                },
            );
        }
        service.register_new_agent(ConnectAgent {
            id: "spawner-1".into(),
            hostname: "spawner-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::VmSpawner,
            capabilities: AgentCapabilities {
                vm_templates: vec![VmTemplate {
                    id: "win-template".into(),
                    os: Os::Windows,
                    tags: Vec::new(),
                }],
                ..Default::default()
            },
        });

        assert!(service.get_next_task_for_agent("spawner-1").is_none());
        let db = service.repo.db().lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        assert!(!run.pending_spawns.contains_key(&4));
        let state = run.state.get("spawner-1").unwrap();
        let result = state.results.get(&4).unwrap();
        assert!(result.result.is_err());
    }

    #[test]
    fn should_fail_waiting_task_when_spawn_task_fails() {
        let service = mk_service(vec![mk_task(5, true)]);
        {
            let mut db = service.repo.db().lock().unwrap();
            let run = db.runs.get_mut(TEST_RUN_ID).unwrap();
            run.pending_spawns.insert(
                5,
                crate::repository::memory::PendingSpawnRequest {
                    task_id: 5,
                    spawn_task_id: 1_000_000_005,
                    spawner_id: "spawner-1".into(),
                    template_id: "win-template".into(),
                    required_os: Some(Os::Windows),
                    created_at: 0,
                },
            );
            run.reserved_tasks.insert(1_000_000_005, "spawner-1".into());
        }
        let mut parameters = TestParameters::new();
        parameters.insert("target_task_id", TestParameter::U64(5));
        service.set_task_as_executed(AgentTaskResult {
            id: 1_000_000_005,
            run_id: TEST_RUN_ID.to_string(),
            scene_id: 0,
            phase_index: 0,
            agent: "spawner-1".into(),
            start: 0,
            end: 1,
            limit: 60_000,
            action: TestActionType::SpawnVm,
            parameters,
            result: Err(MoxidizeError::Other("hypervisor error".into())),
        });

        let db = service.repo.db().lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        assert!(!run.pending_spawns.contains_key(&5));
        let state = run.state.get("spawner-1").unwrap();
        let result = state.results.get(&5).unwrap();
        assert!(result.result.is_err());
    }

    #[test]
    fn should_assign_tasks_in_queue_order_for_single_agent() {
        let service = mk_service(vec![
            mk_task(10, false),
            mk_task(11, false),
            mk_task(12, false),
        ]);
        service.register_new_agent(ConnectAgent {
            id: "tester-queue".into(),
            hostname: "tester-queue".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        let first = service.get_next_task_for_agent("tester-queue").unwrap();
        assert_eq!(first.id, 10);

        service.set_task_as_executed(AgentTaskResult {
            id: first.id,
            run_id: TEST_RUN_ID.to_string(),
            scene_id: first.scene_id,
            phase_index: first.phase_index,
            agent: "tester-queue".into(),
            start: 0,
            end: 1,
            limit: first.limit,
            action: first.action,
            parameters: first.parameters,
            result: Ok(()),
        });

        let second = service.get_next_task_for_agent("tester-queue").unwrap();
        assert_eq!(second.id, 11);
    }

    #[test]
    fn should_clear_required_agent_and_reassign_after_remove_agent() {
        let task = AgentTask {
            id: 20,
            run_id: TEST_RUN_ID.to_string(),
            trace_id: String::new(),
            scene_id: 1,
            phase_index: 0,
            agent: String::new(),
            limit: 1000,
            preparation: false,
            required_role: AgentRole::RunExecutor,
            required_os: Some(Os::Windows),
            required_agent_id: Some("agent-a".into()),
            binding_key: "scene:1:agent:agent-a".into(),
            execution_strategy: SceneExecutionStrategy::Broadcast,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            action: TestActionType::Install,
            parameters: TestParameters::new(),
            scenario_context: None,
            state: TaskState::Pending,
        };
        let service = mk_service(vec![task]);

        service.register_new_agent(ConnectAgent {
            id: "agent-a".into(),
            hostname: "agent-a".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        service.register_new_agent(ConnectAgent {
            id: "agent-b".into(),
            hostname: "agent-b".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.2".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        service.remove_agent("agent-a").unwrap();

        let reassigned = service.get_next_task_for_agent("agent-b").unwrap();
        assert_eq!(reassigned.id, 20);

        let db = service.repo.db().lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        let stored_task = run.scenario.tasks.iter().find(|t| t.id == 20).unwrap();
        assert_eq!(stored_task.required_agent_id, None);
        assert_eq!(stored_task.binding_key, "scene:1");
        assert!(!db.registered_agents.contains_key("agent-a"));
    }

    #[test]
    fn should_remove_scene_binding_and_requeue_for_other_agent() {
        let service = mk_service(vec![mk_task(30, false)]);
        service.register_new_agent(ConnectAgent {
            id: "agent-a".into(),
            hostname: "agent-a".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        service.register_new_agent(ConnectAgent {
            id: "agent-b".into(),
            hostname: "agent-b".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.2".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        {
            let mut db = service.repo.db().lock().unwrap();
            let run = db.runs.get_mut(TEST_RUN_ID).unwrap();
            run.scene_agents.insert("scene:0".into(), "agent-a".into());
        }

        service.remove_agent("agent-a").unwrap();
        let next = service.get_next_task_for_agent("agent-b").unwrap();
        assert_eq!(next.id, 30);
    }

    #[test]
    fn should_store_reported_versions_for_detector() {
        let service = mk_service(Vec::new());
        let inserted = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 1,
                    observed_at: 123,
                    versions: vec![SoftwareVersion {
                        software: "MyApp".into(),
                        version: "1.2.3".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(inserted.len(), 1);
        assert_eq!(inserted[0].software, "myapp");

        let db = service.repo.db().lock().unwrap();
        let v = db
            .software_versions
            .get("detector-1")
            .and_then(|m| m.get("myapp"))
            .cloned()
            .unwrap();
        assert_eq!(v.version, "1.2.3");
    }

    #[test]
    fn should_ignore_duplicate_or_older_report_id() {
        let service = mk_service(Vec::new());
        let first = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 5,
                    observed_at: 1,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "2.0.0".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(first.len(), 1);

        let dup = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 5,
                    observed_at: 2,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "2.0.1".into(),
                    }],
                },
            )
            .unwrap();
        assert!(dup.is_empty());

        let db = service.repo.db().lock().unwrap();
        let v = db
            .software_versions
            .get("detector-1")
            .and_then(|m| m.get("myapp"))
            .cloned()
            .unwrap();
        assert_eq!(v.version, "2.0.0");
    }

    #[test]
    fn should_resolve_triggered_environments_on_matching_version() {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario: TestScenario = serde_yaml::from_str(
                r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes: []
"#,
            )
            .unwrap();
            db_guard.scenarios.insert(scenario.name.clone(), scenario);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
            &db, &scenarios,
        ));

        let inserted = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 10,
                    observed_at: 1,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "1.2.7".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(inserted.len(), 1);

        let db = service.repo.db().lock().unwrap();
        assert_eq!(db.triggered_scenarios.len(), 1);
        assert_eq!(db.triggered_scenarios[0].scenario, "Triggered Scenario");
        assert_eq!(
            db.triggered_scenarios[0].environments,
            vec!["windows-lts".to_string()]
        );
        assert_eq!(db.pending_trigger_runs.len(), 1);
        assert_eq!(db.pending_trigger_runs[0].environment, "windows-lts");
    }

    #[test]
    fn should_activate_triggered_run_when_server_is_idle() {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario: TestScenario = serde_yaml::from_str(
                r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes:
  - name: Install Scene
    execution:
      os: Windows
      requires_fresh_machine: false
    phases:
      - Install
"#,
            )
            .unwrap();
            db_guard.scenarios.insert(scenario.name.clone(), scenario);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
            &db, &scenarios,
        ));

        service.register_new_agent(ConnectAgent {
            id: "tester-1".into(),
            hostname: "tester-1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        let inserted = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 10,
                    observed_at: 1,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "1.2.7".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(inserted.len(), 1);

        let task = service.get_next_task_for_agent("tester-1").unwrap();
        assert_eq!(task.action, TestActionType::Install);
        assert_eq!(task.required_os, Some(Os::Windows));
        assert_eq!(task.required_role, AgentRole::RunExecutor);

        let db = service.repo.db().lock().unwrap();
        assert!(db.runs.values().any(|r| r.active_trigger_run.is_some()));
        assert!(db.pending_trigger_runs.is_empty());
        let run = db
            .runs
            .values()
            .find(|r| r.active_trigger_run.is_some())
            .unwrap();
        assert!(run.created_at > 0, "timeouts need a creation time");
        assert!(
            !run.pending_queue.is_empty(),
            "the phase queue must be built"
        );
        let version = run
            .scenario
            .scenario
            .parameters
            .global
            .get("trigger_version");
        assert!(matches!(version, Some(TestParameter::Text(v)) if v == "1.2.7"));
    }

    #[test]
    fn should_not_enqueue_same_trigger_inside_cooldown_window() {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            let scenario: TestScenario = serde_yaml::from_str(
                r#"
name: Triggered Scenario
description: Trigger test
variables: {}
parameters: {}
scene_preparation: {}
actions: []
files: []
triggers:
  - software: myapp
    cooldown: 300s
    version_allowlist:
      - "1.2.*"
    environment_matrix:
      - version_pattern: "1.2.*"
        environments:
          - name: windows-lts
            os: Windows
            role: Tester
scenes: []
"#,
            )
            .unwrap();
            db_guard.scenarios.insert(scenario.name.clone(), scenario);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
            &db, &scenarios,
        ));

        let first = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 1,
                    observed_at: 1,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "1.2.7".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(first.len(), 1);

        let second = service
            .report_agent_versions(
                "detector-1",
                SoftwareVersionReport {
                    report_id: 2,
                    observed_at: 2,
                    versions: vec![SoftwareVersion {
                        software: "myapp".into(),
                        version: "1.2.7".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(second.len(), 1);

        let db = service.repo.db().lock().unwrap();
        assert_eq!(db.triggered_scenarios.len(), 1);
        assert_eq!(db.pending_trigger_runs.len(), 1);
    }

    #[test]
    fn quick_run_rejects_oversized_inline_scenario() {
        let service = mk_service(Vec::new());
        let big = "x".repeat(super::MAX_INLINE_SCENARIO_BYTES + 1);
        let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
            inline_scenario: Some(big),
            ..Default::default()
        });
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("byte limit"));
    }

    #[test]
    fn quick_run_rejects_too_many_parameter_overrides() {
        let service = mk_service(Vec::new());
        let overrides: std::collections::BTreeMap<String, String> = (0
            ..=super::MAX_OVERRIDE_ENTRIES)
            .map(|i| (format!("key{i}"), "v".into()))
            .collect();
        let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
            parameter_overrides: overrides,
            ..Default::default()
        });
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("exceeds limit"));
    }

    #[test]
    fn quick_run_rejects_oversized_override_value() {
        let service = mk_service(Vec::new());
        let big_value = "v".repeat(super::MAX_OVERRIDE_VALUE_LEN + 1);
        let mut overrides = std::collections::BTreeMap::new();
        overrides.insert("key".to_string(), big_value);
        let result = service.quick_run(moxidize_core::api::user_actions::QuickRunConfig {
            parameter_overrides: overrides,
            ..Default::default()
        });
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("byte limit"));
    }

    #[test]
    fn should_recover_scenarios_after_read_lock_poisoning() {
        let known_name = "known-scenario";
        let scenarios = Arc::new(std::sync::RwLock::new(vec![TestScenario {
            name: known_name.to_string(),
            ..Default::default()
        }]));

        let poison_scenarios = scenarios.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poison_scenarios.write().unwrap();
            panic!("deliberately poisoning the scenarios RwLock");
        })
        .join();
        assert!(scenarios.is_poisoned());

        let db = Arc::new(Mutex::new(Database::default()));
        let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(
            &db, &scenarios,
        ));

        let result = service.get_scenario(known_name);
        assert_eq!(result.unwrap().name, known_name);
    }
}

#[cfg(test)]
mod reload_tests {
    use super::*;
    use crate::repository::memory::{Database, MemoryRepository};
    use std::sync::{Arc, Mutex, RwLock};

    const SOLO: &str = "name: NAME\ndescription: d\nvariables: {}\nparameters: {}\nactions: []\nscene_preparation: {}\nscenes:\n  - name: s\n    phases: [Install]\n";

    fn dir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mox-reload-{}-{}-{}",
            tag,
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn service() -> (ProductionService, Arc<RwLock<Vec<TestScenario>>>) {
        let db = Arc::new(Mutex::new(Database::default()));
        let scenarios = Arc::new(RwLock::new(Vec::<TestScenario>::new()));
        (
            ProductionService::new(MemoryRepository::new(&db, &scenarios)),
            scenarios,
        )
    }

    fn names(s: &Arc<RwLock<Vec<TestScenario>>>) -> Vec<String> {
        s.read().unwrap().iter().map(|x| x.name.clone()).collect()
    }

    #[test]
    fn a_reload_replaces_the_scenarios_and_reports_skipped_files() {
        let d = dir("partial");
        std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
        std::fs::write(d.join("b.yaml"), "name: [broken\n").unwrap();
        let (svc, scenarios) = service();

        let out = svc.reload_scenarios_from(&d);

        assert_eq!(out.loaded, 1);
        assert!(!out.kept_previous);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(out.errors[0].file, "b.yaml");
        assert_eq!(names(&scenarios), ["alpha"]);
    }

    #[test]
    fn a_reload_where_every_file_is_broken_keeps_the_previous_scenarios() {
        let d = dir("allbroken");
        std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
        let (svc, scenarios) = service();
        assert_eq!(svc.reload_scenarios_from(&d).loaded, 1);

        std::fs::write(d.join("a.yaml"), "name: [oops\n").unwrap();
        let out = svc.reload_scenarios_from(&d);

        assert!(out.kept_previous);
        assert_eq!(out.loaded, 1);
        assert_eq!(out.errors.len(), 1);
        assert_eq!(
            names(&scenarios),
            ["alpha"],
            "a typo must not empty the list"
        );
    }

    #[test]
    fn deleting_every_file_cleanly_does_empty_the_list() {
        let d = dir("emptied");
        std::fs::write(d.join("a.yaml"), SOLO.replace("NAME", "alpha")).unwrap();
        let (svc, scenarios) = service();
        svc.reload_scenarios_from(&d);
        std::fs::remove_file(d.join("a.yaml")).unwrap();

        let out = svc.reload_scenarios_from(&d);

        assert_eq!(
            (out.loaded, out.errors.len(), out.kept_previous),
            (0, 0, false)
        );
        assert!(names(&scenarios).is_empty());
    }

    #[test]
    fn a_reload_follows_a_main_yaml_edit() {
        let d = dir("group");
        std::fs::write(d.join("main.yaml"), "parameters:\n  app: one\n").unwrap();
        std::fs::write(
            d.join("x.yaml"),
            "name: x\nscenes:\n  - name: s\n    phases: [Install]\n",
        )
        .unwrap();
        let (svc, scenarios) = service();
        svc.reload_scenarios_from(&d);
        let app = |s: &Arc<RwLock<Vec<TestScenario>>>| {
            String::try_from(s.read().unwrap()[0].parameters.global.get("app").unwrap()).unwrap()
        };
        assert_eq!(app(&scenarios), "one");

        std::fs::write(d.join("main.yaml"), "parameters:\n  app: two\n").unwrap();
        svc.reload_scenarios_from(&d);

        assert_eq!(app(&scenarios), "two");
    }
}

#[cfg(test)]
mod file_preflight_tests {
    use super::*;
    use crate::repository::memory::{Database, MemoryRepository};
    use moxidize_core::{
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
        scenario::TestScenario,
    };

    const SCENARIO: &str = r#"
name: needs-files
description: t
variables: {}
parameters:
  windows:
    $installer: MyApp.msi
  linux:
    $installer: myapp.deb
actions: []
files: [MyApp.msi, myapp.deb]
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;

    #[test]
    fn a_run_is_refused_until_its_installer_is_uploaded() {
        let dir = std::env::temp_dir().join(format!(
            "mox-files-{}-{}",
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
        db.lock()
            .unwrap()
            .scenarios
            .insert(scenario.name.clone(), scenario);
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(MemoryRepository::new(&db, &scenarios))
            .with_workspace_dir(dir.clone());
        service.register_new_agent(ConnectAgent {
            id: "w1".into(),
            hostname: "w1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });

        let err = service
            .start_scenario_with_lab("needs-files".into(), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("MyApp.msi") && err.contains("upload"), "{err}");
        assert!(
            !err.contains("myapp.deb"),
            "no Linux agent is connected: {err}"
        );
        assert!(db.lock().unwrap().runs.is_empty());

        std::fs::write(dir.join("MyApp.msi"), b"x").unwrap();
        assert!(service
            .start_scenario_with_lab("needs-files".into(), None)
            .is_ok());
    }
}

#[cfg(test)]
mod profile_run_tests {
    use super::*;
    use crate::repository::memory::{Database, MemoryRepository};
    use moxidize_core::{
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
        parameters::TestParameter,
        scenario::TestScenario,
    };

    const SCENARIO: &str = r#"
name: versioned
description: t
variables:
  windows:
    version: "0.0.1"
parameters:
  windows:
    $installer: "myapp-${version}.msi"
files: ["myapp-${version}.msi"]
required_variables: [version]
default_profiles: [env]
actions: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
laboratories:
  - id: lab
    variables:
      version: "lab-version"
"#;

    const NEEDS_VERSION: &str = r#"
name: needs
description: t
variables: {}
parameters:
  $installer: "myapp-${version}.msi"
required_variables: [version]
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;

    struct Fx {
        service: ProductionService,
        db: Arc<Mutex<Database>>,
        files: std::path::PathBuf,
    }

    fn fixture(tag: &str) -> Fx {
        let root = std::env::temp_dir().join(format!(
            "mox-profrun-{tag}-{}-{}",
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        let files = root.join("files");
        let profiles = root.join("profiles");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::create_dir_all(&profiles).unwrap();
        std::fs::write(
            profiles.join("env.yaml"),
            "variables:\n  server: s1\n  api_key: abc123\n",
        )
        .unwrap();
        std::fs::write(
            profiles.join("rel-2.yaml"),
            "variables:\n  version: \"2.0.0\"\n",
        )
        .unwrap();
        let db = Arc::new(Mutex::new(Database::default()));
        for yaml in [SCENARIO, NEEDS_VERSION] {
            let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
            db.lock().unwrap().scenarios.insert(s.name.clone(), s);
        }
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(MemoryRepository::new(&db, &scenarios))
            .with_workspace_dir(root.clone());
        service.load_profiles_from(&profiles);
        service.register_new_agent(ConnectAgent {
            id: "w1".into(),
            hostname: "w1".into(),
            os: Os::Windows,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        Fx { service, db, files }
    }

    fn windows_version(f: &Fx, run: &str) -> String {
        let db = f.db.lock().unwrap();
        let r = &db.runs[run];
        let merged = r
            .scenario
            .scenario
            .merge_variables_with_lab(r.scenario.lab.as_ref());
        match merged.windows.0.get("version") {
            Some(TestParameter::Text(t)) => t.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_profile_beats_the_template_even_in_the_os_bucket_and_the_lab() {
        let f = fixture("beats");
        std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
        let run = f
            .service
            .start_scenario_with_profiles(
                "versioned".into(),
                Some("lab".into()),
                vec!["rel-2".into()],
            )
            .unwrap();
        assert_eq!(windows_version(&f, &run), "2.0.0");
        let db = f.db.lock().unwrap();
        // The scenario's own default profile came first, then the one the run named.
        assert_eq!(db.runs[&run].profiles, vec!["env", "rel-2"]);
        assert_eq!(
            db.runs[&run]
                .profile_values
                .get("version")
                .map(String::as_str),
            Some("2.0.0")
        );
        assert_eq!(
            db.runs[&run]
                .profile_values
                .get("server")
                .map(String::as_str),
            Some("s1")
        );
    }

    #[test]
    fn credential_like_values_are_masked_in_the_record_and_in_the_listing() {
        let f = fixture("mask");
        std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
        let run = f
            .service
            .start_scenario_with_profiles("versioned".into(), None, vec!["rel-2".into()])
            .unwrap();
        assert_eq!(
            f.db.lock().unwrap().runs[&run].profile_values["api_key"],
            "***"
        );
        let listed = f.service.list_profiles();
        let env = listed.iter().find(|p| p.name == "env").unwrap();
        assert_eq!(env.variables["api_key"], "***");
        assert_eq!(env.variables["server"], "s1");
    }

    #[test]
    fn explicit_overrides_beat_profiles_and_the_os_bucket() {
        let f = fixture("override");
        std::fs::write(f.files.join("myapp-9.9.9.msi"), b"x").unwrap();
        let run = f
            .service
            .start_run(
                "versioned".into(),
                None,
                RunOptions {
                    profiles: vec!["rel-2".into()],
                    variable_overrides: [("version".to_string(), "9.9.9".to_string())].into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(windows_version(&f, &run), "9.9.9");
        assert_eq!(
            f.db.lock().unwrap().runs[&run].profile_values["version"],
            "9.9.9"
        );
    }

    #[test]
    fn the_file_check_sees_through_the_version_variable() {
        let f = fixture("preflight");
        let err = f
            .service
            .start_scenario_with_profiles("versioned".into(), None, vec!["rel-2".into()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("myapp-2.0.0.msi") && err.contains("upload"),
            "{err}"
        );
        assert!(f.db.lock().unwrap().runs.is_empty());
    }

    #[test]
    fn a_missing_required_variable_names_it_and_the_profiles_that_exist() {
        let f = fixture("required");
        let err = f
            .service
            .start_scenario_with_lab("needs".into(), None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("version") && err.contains("--profile"),
            "{err}"
        );
        assert!(err.contains("env, rel-2"), "{err}");
        std::fs::write(f.files.join("myapp-2.0.0.msi"), b"x").unwrap();
        let started =
            f.service
                .start_scenario_with_profiles("needs".into(), None, vec!["rel-2".into()]);
        assert!(started.is_ok(), "{started:?}");
    }

    #[test]
    fn a_quick_run_refused_at_start_names_the_scenario_not_its_transient_copy() {
        let f = fixture("quickname");
        let err = f
            .service
            .quick_run(moxidize_core::api::user_actions::QuickRunConfig {
                inline_scenario: Some(NEEDS_VERSION.to_string()),
                ..Default::default()
            })
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("Scenario 'needs'") && !err.contains("quickrun"),
            "{err}"
        );
    }

    #[test]
    fn an_action_the_scenario_does_not_define_refuses_the_run() {
        let f = fixture("undefined");
        let yaml = NEEDS_VERSION.replace("name: needs", "name: typo").replace(
            "      - Install\n",
            "      - Install\n      - NoSuchAction\n",
        );
        let s: TestScenario = serde_yaml::from_str(&yaml).unwrap();
        f.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
        let err = f
            .service
            .start_scenario_with_profiles("typo".into(), None, vec!["rel-2".into()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("NoSuchAction") && err.contains("does not define"),
            "{err}"
        );
        assert!(f.db.lock().unwrap().runs.is_empty());
    }

    #[test]
    fn an_unknown_profile_is_refused_with_the_available_ones() {
        let f = fixture("unknown");
        let err = f
            .service
            .start_scenario_with_profiles("versioned".into(), None, vec!["nope".into()])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unknown profile 'nope'") && err.contains("rel-2"),
            "{err}"
        );
    }

    #[test]
    fn a_trigger_applies_its_profiles_and_the_detected_version_wins() {
        let f = fixture("trigger");
        let yaml = r#"
name: triggered
description: t
variables: {}
parameters:
  $installer: "myapp-${trigger_version}.msi"
required_variables: [server]
default_profiles: [env]
triggers:
  - software: myapp
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Install
"#;
        let s: TestScenario = serde_yaml::from_str(yaml).unwrap();
        f.db.lock().unwrap().scenarios.insert(s.name.clone(), s);
        {
            let mut db = f.db.lock().unwrap();
            db.pending_trigger_runs
                .push(crate::repository::memory::QueuedTriggeredRun {
                    scenario: "triggered".into(),
                    software: "myapp".into(),
                    version: "3.1.4".into(),
                    environment: "default".into(),
                    ..Default::default()
                });
            let set = f.service.profiles.read().unwrap();
            triggers::maybe_activate_next_triggered_scenario(&mut db, None, &set);
        }
        let db = f.db.lock().unwrap();
        let run = db.runs.values().next().expect("the trigger started a run");
        assert_eq!(run.profiles, vec!["env"]);
        assert_eq!(run.profile_values["server"], "s1");
        assert_eq!(run.profile_values["trigger_version"], "3.1.4");
    }
}

#[cfg(test)]
mod cleanup_failure_tests {
    use super::*;
    use crate::repository::memory::{Database, MemoryRepository, RunState};
    use moxidize_core::{
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
        err::MoxidizeError,
        scenario::TestScenario,
        tasks::AgentTaskResult,
    };

    const SCENARIO: &str = r#"
name: cleans-up
description: t
variables: {}
parameters: {}
actions: []
files: []
scene_preparation:
  cleanup:
    actions:
      - CleanTmpFolder
scenes:
  - name: s
    phases:
      - Wait
"#;

    /// Runs the scenario to the end on one agent; `fail` says which task ids fail.
    fn run_to_end(fail: impl Fn(&moxidize_core::tasks::AgentTask) -> bool) -> (Database, String) {
        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
        db.lock()
            .unwrap()
            .scenarios
            .insert(scenario.name.clone(), scenario);
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let service = ProductionService::new(MemoryRepository::new(&db, &scenarios));
        service.register_new_agent(ConnectAgent {
            id: "a1".into(),
            hostname: "host-a1".into(),
            os: Os::Linux,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        let run_id = service
            .start_scenario_with_lab("cleans-up".into(), None)
            .unwrap();
        let mut guard = 0;
        while let Some(task) = service.get_next_task_for_agent("a1") {
            let mut result = AgentTaskResult::from(task.clone());
            result.agent = "a1".into();
            result.result = if fail(&task) {
                Err(MoxidizeError::Other("nothing to clean".into()))
            } else {
                Ok(())
            };
            service.set_task_as_executed(result);
            guard += 1;
            assert!(guard < 20, "the run never ended");
        }
        let snapshot = db.lock().unwrap().clone();
        (snapshot, run_id)
    }

    #[test]
    fn a_failing_cleanup_task_does_not_fail_the_scene_or_the_run() {
        let (db, run_id) = run_to_end(|t| t.ignore_failure);
        let run = &db.runs[&run_id];
        assert!(
            run.scenario.tasks.iter().any(|t| t.ignore_failure),
            "cleanup tasks are marked"
        );
        assert_eq!(run.run_state, RunState::Completed);
        let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
        assert_eq!(report.data.status, "pass");
        let statuses: Vec<&str> = report.data.scenes[0]
            .tasks
            .iter()
            .flat_map(|t| t.results.iter().map(|r| r.status.as_str()))
            .collect();
        assert!(statuses.contains(&"ignored"), "{statuses:?}");
        assert!(!statuses.contains(&"fail"), "{statuses:?}");
        assert!(report.report.contains("⚠️"), "{}", report.report);
        let junit = crate::services::production::archive::junit_xml(&report.data, 1000);
        assert!(junit.contains("failures=\"0\""), "{junit}");
        assert!(junit.contains("cleanup failed (ignored)"), "{junit}");
    }

    #[test]
    fn a_failing_scene_task_still_fails_the_run() {
        let (db, run_id) = run_to_end(|t| !t.ignore_failure);
        assert_eq!(db.runs[&run_id].run_state, RunState::Failed);
        let report = ProductionService::build_report(&db, Some(&run_id)).unwrap();
        assert_eq!(report.data.status, "fail");
    }
}
