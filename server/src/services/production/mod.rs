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
    attribution,
    evidence::EvidenceStore,
    expectations::{ExpectationResult, ObservedExchange},
    mock,
    vm_pool::{self as pool, PoolConfig},
    Attribution, ServerServices,
};
use crate::repository::memory::{RunState, SpawnedVm};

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
mod report;
mod runs;
mod server_tasks;
mod traffic;
mod triggers;

#[cfg(test)]
mod pool_tests;

pub(crate) use matching::{has_task_result, is_server_action, matches_task_requirements};

/// Fails, as the server, every task of `binding_key` in `run_id` that has no result
/// yet, and settles the run as any result does (a critical task aborts it, the last
/// result ends it). Returns how many tasks were failed.
///
/// A real result the agent sends later for one of these tasks is still recorded,
/// under the agent's id next to the server's failure (`Database::set_task` dedups per
/// agent): the report then shows both, and the run's outcome stays the one already
/// settled. It is kept on purpose, as evidence of what the machine did.
pub(crate) fn fail_binding_tasks(
    db: &mut crate::repository::memory::Database,
    run_id: &str,
    binding_key: &str,
    message: &str,
) -> usize {
    let mut failed = 0;
    loop {
        let Some(task) = db.runs.get(run_id).and_then(|run| {
            run.scenario
                .tasks
                .iter()
                .find(|t| t.binding_key == binding_key && !matching::has_task_result(run, t.id))
                .cloned()
        }) else {
            return failed;
        };
        if let Some(run) = db.runs.get_mut(run_id) {
            run.reserved_tasks.remove(&task.id);
        }
        let now = now_milliseconds();
        ProductionService::record_result(
            db,
            AgentTaskResult {
                outputs: Default::default(),
                id: task.id,
                run_id: run_id.to_string(),
                scene_id: task.scene_id,
                phase_index: task.phase_index,
                agent: "server".to_string(),
                start: now,
                end: now,
                limit: task.limit,
                action: task.action,
                parameters: task.parameters,
                result: Err(MoxidizeError::Other(message.to_string())),
            },
        );
        let recorded = db
            .runs
            .get(run_id)
            .map_or(true, |run| matching::has_task_result(run, task.id));
        if !recorded {
            log::error!(
                "Run {run_id}: could not record the failure of task {}",
                task.id
            );
            return failed;
        }
        failed += 1;
    }
}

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
    mock_files: mock::MockFiles,
    /// Profiles offered to runs (see `moxidize_core::profile`); replaced on reload.
    profiles: Arc<std::sync::RwLock<moxidize_core::profile::ProfileSet>>,
    /// How long a run may stay `Running` before the reaper aborts it, in milliseconds
    /// (0 = never). Shared with the reaper task.
    run_timeout_ms: Arc<std::sync::atomic::AtomicI64>,
    /// The snapshot VM pool for `requires_fresh_machine` scenes, when configured.
    /// Shared with the lifecycle tick.
    vm_pool: Arc<std::sync::RwLock<Option<Arc<PoolConfig>>>>,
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

    /// Abort runs still `Running` after `secs` seconds (0 disables it).
    pub fn with_run_timeout_secs(self, secs: u64) -> Self {
        self.run_timeout_ms.store(
            (secs as i64).saturating_mul(1_000),
            std::sync::atomic::Ordering::Relaxed,
        );
        self
    }

    /// Serve `requires_fresh_machine` scenes from this VM pool instead of a `VmSpawner`.
    /// Start its driver with [`Self::spawn_vm_pool_driver`].
    pub fn with_vm_pool(self, cfg: Arc<PoolConfig>) -> Self {
        *self.vm_pool.write().unwrap_or_else(|p| p.into_inner()) = Some(cfg);
        self
    }

    /// The VM pool, when one is configured.
    pub fn vm_pool(&self) -> Option<Arc<PoolConfig>> {
        self.vm_pool
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Starts the pool driver (needs a Tokio runtime). A no-op without a pool.
    pub fn spawn_vm_pool_driver(&self, backend: Arc<dyn crate::services::vm_pool::VmBackend>) {
        if let Some(cfg) = self.vm_pool() {
            crate::services::vm_pool::PoolDriver::new(cfg, backend, self.repo.db().clone()).spawn();
        }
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
        let run_timeout_ms: Arc<std::sync::atomic::AtomicI64> = Arc::default();
        let tick_run_timeout = run_timeout_ms.clone();
        let repo: Arc<dyn Repository> = Arc::new(repo);
        let tick_evidence = evidence.clone();
        let db = repo.db().clone();
        let traffic: Arc<Mutex<traffic::TrafficBuffer>> = Arc::default();
        let tick_traffic = traffic.clone();
        let vm_pool: Arc<std::sync::RwLock<Option<Arc<PoolConfig>>>> = Arc::default();
        let tick_pool = vm_pool.clone();
        // Only start the background lifecycle task when a Tokio runtime is present.
        // In unit tests that use #[test] (not #[tokio::test]) there is no runtime.
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
                ticker.tick().await; // skip the immediate first tick
                loop {
                    ticker.tick().await;
                    {
                        let mut db = db.lock().unwrap_or_else(|p| p.into_inner());
                        let pool = tick_pool.read().unwrap_or_else(|p| p.into_inner()).clone();
                        triggers::maybe_activate_next_triggered_scenario(
                            &mut db,
                            tick_logs.as_deref(),
                            &tick_profiles.read().unwrap_or_else(|p| p.into_inner()),
                            pool.as_deref(),
                        );
                        lifecycle::expire_pending_spawns(&mut db);
                        lifecycle::expire_pending_builds(&mut db);
                        lifecycle::expire_unmatched_tasks(&mut db, pool.as_deref());
                        let timeout_ms =
                            tick_run_timeout.load(std::sync::atomic::Ordering::Relaxed);
                        if lifecycle::expire_stale_runs(&mut db, timeout_ms) > 0 {
                            db.save();
                        }
                        lifecycle::evict_stale_agents(&mut db, pool.as_deref());
                        lifecycle::prune_stale_registered_agents(&mut db, pool.as_deref());
                    }
                    // Archive before pruning: the bundle outlives the in-memory run. The
                    // files are written on a blocking thread with the lock released.
                    if let Some(store) = &tick_evidence {
                        let (db, store, logs) = (db.clone(), store.clone(), tick_logs.clone());
                        let archiving = tokio::task::spawn_blocking(move || {
                            archive::archive_pending(&db, |prepared| {
                                archive::write_bundle(&store, prepared, logs.as_deref())
                            })
                        });
                        if let Err(e) = archiving.await {
                            log::error!("Archiving task failed: {}", e);
                        }
                    }
                    let mut db = db.lock().unwrap_or_else(|p| p.into_inner());
                    lifecycle::prune_completed_runs(&mut db, tick_evidence.is_some());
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
            mock_files: mock::MockFiles::default(),
            profiles: tick_profiles_owner,
            run_timeout_ms,
            vm_pool,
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

    /// The run a request of `agent` is mocked for: the given one, else the first
    /// running run the agent is in.
    fn mock_run_id(
        db: &crate::repository::memory::Database,
        agent: &str,
        run_id: Option<&str>,
    ) -> Option<String> {
        match run_id {
            Some(id) => Some(id.to_string()),
            None => db
                .agent_runs
                .get(agent)?
                .iter()
                .find(|id| {
                    db.runs
                        .get(*id)
                        .is_some_and(|r| r.run_state == RunState::Running)
                })
                .cloned(),
        }
    }

    /// `mock_decision` with the file store behind `load`. The files the run's rules name
    /// are loaded first, with the database lock released; the rules are then run under
    /// the lock (their counters live in the run) without touching the disk.
    fn mock_decision_with<L>(
        &self,
        agent: &str,
        run_id: Option<&str>,
        request: &mock::MockRequest,
        load: L,
    ) -> Option<(mock::MockMode, mock::MockDecision)>
    where
        L: Fn(&str) -> Option<Arc<Vec<u8>>>,
    {
        let files: Vec<String> = {
            let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            let run_id = Self::mock_run_id(&db, agent, run_id)?;
            db.runs
                .get(&run_id)?
                .mocks
                .rules
                .iter()
                .filter_map(|rule| rule.body_file.clone())
                .collect()
        };
        let loaded: std::collections::HashMap<String, Arc<Vec<u8>>> = files
            .into_iter()
            .filter_map(|name| Some((name.clone(), load(&name)?)))
            .collect();

        let mut guard = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let db = &mut *guard;
        let run_id = Self::mock_run_id(db, agent, run_id)?;
        let agent = db.agents.get(agent)?.clone();
        let run = db.runs.get_mut(&run_id)?;
        let mode = run.scenario.mock_mode;
        if mode == mock::MockMode::Off {
            return None;
        }
        // Where this machine is (its lane's cursor in a per-machine scene, else the run's).
        let (scene, phase) = crate::services::progress::Cursors::of(run)
            .position_of(&agent.id)
            .unwrap_or_default();
        let ctx = mock::MockContext {
            agent: &agent,
            run_id: &run_id,
            scene,
            phase,
        };
        let decision = mock::decide(&mut run.mocks, request, &ctx, |name| {
            loaded.get(name).map(|bytes| bytes.to_vec())
        });
        Some((mode, decision))
    }

    /// Which run and agent sent `request`. The scripts are copied out and evaluated by
    /// `eval` with the database lock released (a script is user code and may be slow);
    /// the lock is taken again to resolve the agents they named and to remember sessions.
    fn attribute_with<E>(&self, peer_ip: &str, request: &mock::MockRequest, eval: E) -> Attribution
    where
        E: Fn(&str, &str, &mock::MockRequest) -> Result<Option<attribution::Claim>, String>,
    {
        let scripted: Vec<(String, String)> = {
            let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
            db.runs
                .iter()
                .filter(|(_, r)| r.run_state == RunState::Running)
                .filter_map(|(id, r)| Some((id.clone(), r.scenario.attribution_script.clone()?)))
                .collect()
        };
        let mut said: Vec<(String, attribution::Claim)> = Vec::new();
        for (run_id, script) in scripted {
            match eval(&script, peer_ip, request) {
                Ok(Some(claim)) => said.push((run_id, claim)),
                Ok(None) => {}
                Err(e) => log::debug!("attribution script of run {run_id}: {e}"),
            }
        }
        if said.is_empty() {
            return Attribution::Unclaimed;
        }

        let mut guard = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let db = &mut *guard;
        let mut claims: Vec<(String, String, &'static str, Option<String>)> = Vec::new();
        for (run_id, claim) in said {
            let Some(run) = db
                .runs
                .get(&run_id)
                .filter(|r| r.run_state == RunState::Running)
            else {
                continue;
            };
            let named = claim.agent.as_deref().and_then(|name| {
                db.agents
                    .values()
                    .filter(|a| {
                        db.agent_runs
                            .get(&a.id)
                            .is_some_and(|runs| runs.contains(&run_id))
                    })
                    .find(|a| a.id == name || a.hostname.eq_ignore_ascii_case(name) || a.ip == name)
                    .map(|a| a.id.clone())
            });
            let remembered = claim
                .session
                .as_deref()
                .and_then(|s| run.sessions.get(&attribution::session_key(s)).cloned());
            match (named, remembered) {
                (Some(id), _) => claims.push((run_id, id, "script", claim.session)),
                (None, Some(id)) => claims.push((run_id, id, "session", claim.session)),
                (None, None) => {}
            }
        }
        match claims.len() {
            0 => Attribution::Unclaimed,
            1 => {
                let (run_id, agent_id, method, session) = claims.remove(0);
                let Some(agent) = db.agents.get(&agent_id).cloned() else {
                    return Attribution::Unclaimed;
                };
                if let (Some(session), Some(run)) = (session, db.runs.get_mut(&run_id)) {
                    run.sessions
                        .insert(attribution::session_key(&session), agent_id);
                }
                Attribution::Claimed {
                    agent,
                    run_id,
                    method,
                }
            }
            _ => Attribution::Ambiguous(claims.into_iter().map(|c| c.0).collect()),
        }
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
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.lab_slots();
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
            per_machine: Default::default(),
            max_parallel: Default::default(),
            lane: Default::default(),
            machine_variables: Default::default(),
            execution_strategy: SceneExecutionStrategy::Singleton,
            target_environments: Vec::new(),
            requires_fresh_machine: false,
            critical: false,
            ignore_failure: false,
            retain_installs: false,
            action: TestActionType::SpawnVm,
            parameters,
            scenario_context: None,
            state: TaskState::Pending,
        }
    }

    /// Remembers the VM a spawner provisioned so it is released when the run ends.
    /// A spawn that reports no `vm_id` (the shell-command fallback cannot know it)
    /// stays unrecorded and is not released.
    fn record_spawned_vm(
        db: &mut crate::repository::memory::Database,
        run_id: &str,
        task: &AgentTaskResult,
    ) {
        let text = |key: &str| {
            task.parameters
                .get(key)
                .and_then(|v| String::try_from(v).ok())
        };
        let (Some(vm_id), Some(template_id)) = (text("vm_id"), text("template_id")) else {
            return;
        };
        if let Some(run) = db.runs.get_mut(run_id) {
            run.spawned_vms.push(SpawnedVm {
                spawner_id: task.agent.clone(),
                vm_id,
                template_id,
            });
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
        let run = db.runs.get(&task.run_id)?;
        if let Some(task_id) = task_id_hint {
            if run.scenario.tasks.iter().any(|t| t.id == task_id) {
                return Some((task.run_id.clone(), task_id));
            }
        }
        run.pending_spawns
            .values()
            .find(|p| p.spawn_task_id == task.id)
            .map(|pending| (task.run_id.clone(), pending.task_id))
    }

    /// The next task of `run_id` for `agent`. With a VM pool, a fresh task goes only to
    /// the agent of its binding's `Bound` lease, and a pool VM's agent only gets the
    /// tasks of its own lease.
    fn get_task_from_run(
        db: &crate::repository::memory::Database,
        run_id: &str,
        agent: &ConnectAgent,
        pool_cfg: Option<&PoolConfig>,
    ) -> Option<AgentTask> {
        let run = db.runs.get(run_id)?;
        let is_pool_agent = pool_cfg.is_some_and(|cfg| cfg.is_pool_hostname(&agent.hostname));
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.lab_slots();

        // Where each part of the run may start: the front of the pending queue for ordinary tasks,
        // one cursor per machine for the lanes of per-machine scenes (`progress`).
        let cursors = crate::services::progress::Cursors::of(run);
        let (active_scene_id, active_phase) = cursors.global()?;

        for task in &run.scenario.tasks {
            if matching::is_server_action(&task.action) {
                continue;
            }
            if !cursors.is_open(task) {
                continue;
            }
            if matching::has_task_result(run, task.id) {
                continue;
            }
            if let Some(owner) = run.reserved_tasks.get(&task.id) {
                if owner != &agent.id {
                    continue;
                }
            } else if pool_cfg.is_none() && task.requires_fresh_machine && agent.role.is_executor()
            {
                continue;
            }
            if pool_cfg.is_some()
                && (task.requires_fresh_machine || is_pool_agent)
                && pool::bound_agent(db, run_id, &task.binding_key) != Some(agent.id.as_str())
            {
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
                let template_id = matching::template_for_os(spawner, &task.required_os)?;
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
        .filter(|t| matching::is_expectation(&t.action))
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

/// Most recent archived runs `list_run_summaries` adds to the live ones.
const ARCHIVED_RUNS_LISTED: usize = 200;

/// A `RunSummary` for a run that is only in the evidence archive.
fn archived_run_summary(e: &crate::services::evidence::RunIndexEntry) -> super::RunSummary {
    let state = match e.status.as_str() {
        "pass" => moxidize_core::api::run::RunState::Completed,
        "incomplete" => moxidize_core::api::run::RunState::Aborted,
        _ => moxidize_core::api::run::RunState::Failed,
    };
    let total_tasks = e.tasks_passed + e.tasks_failed;
    let completed_at = if e.created_ms > 0 && e.duration_ms > 0 {
        e.created_ms + e.duration_ms
    } else {
        e.archived_ms
    };
    super::RunSummary {
        run_id: e.run_id.clone(),
        scenario: e.scenario.clone(),
        total_tasks,
        completed_tasks: total_tasks,
        pending_tasks: 0,
        state,
        started_at: e.created_ms,
        completed_at: Some(completed_at),
        started_by: e.started_by.clone(),
        profiles: e.profiles.clone(),
        ignore_fresh: e.ignore_fresh,
    }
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
        started_at: run.created_at,
        completed_at: run.completed_at,
        started_by: run.started_by.clone(),
        profiles: run.profiles.clone(),
        ignore_fresh: run.ignore_fresh,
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
    /// Clear `requires_fresh_machine` on every scene, for this run only.
    pub ignore_fresh: bool,
}

/// Names of the scenes that ask for a fresh machine and run on several machines
/// (`Broadcast`, `Iterate` or `Percentage` over targets). Each copy is pinned to one
/// agent at start, which a `VmSpawner` VM never is: without a VM pool these would wait
/// forever.
fn fresh_scenes_on_several_machines(scenario: &TestScenario) -> Vec<String> {
    scenario
        .scenes
        .iter()
        .filter(|scene| scene.execution.requires_fresh_machine)
        .filter(|scene| {
            scenario
                .resolve_scene_machine_targets(scene)
                .is_some_and(|t| {
                    !t.environments.is_empty()
                        && t.effective_strategy() != SceneExecutionStrategy::Singleton
                })
        })
        .map(|scene| scene.name.clone())
        .collect()
}

/// With a VM pool: names of the fresh multi-machine scenes that were not expanded into
/// one copy per pool VM because no registered pool agent matched. Run as is they would
/// take one VM, silently.
fn unexpanded_fresh_scenes(
    calculated: &crate::domains::scenario::CalculatedScenario,
) -> Vec<String> {
    let mut names: Vec<String> = calculated
        .tasks
        .iter()
        .filter(|t| {
            t.requires_fresh_machine
                && !t.target_environments.is_empty()
                && t.execution_strategy != SceneExecutionStrategy::Singleton
                && t.required_agent_id.is_none()
        })
        .map(|t| {
            format!(
                "'{}'",
                calculated
                    .scenes
                    .get(&t.scene_id)
                    .cloned()
                    .unwrap_or_default()
            )
        })
        .collect();
    names.dedup();
    names
}

/// Clears `requires_fresh_machine` on every scene; returns how many scenes had it set.
pub fn clear_fresh_machine(scenario: &mut TestScenario) -> usize {
    let mut cleared = 0;
    for scene in &mut scenario.scenes {
        if scene.execution.requires_fresh_machine {
            scene.execution.requires_fresh_machine = false;
            cleared += 1;
        }
    }
    cleared
}

/// What was applied to a run, for the record.
pub(super) struct AppliedValues {
    pub profiles: Vec<String>,
    pub values: std::collections::BTreeMap<String, String>,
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
        let pool_cfg = self.vm_pool();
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
        // A pending spawn goes to whichever executor registers next, which with a pool
        // could be any agent reconnecting: the pool has no pending spawns of its own.
        if info.role.is_executor() && pool_cfg.is_none() {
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
            // A pool VM's work is all leased, and the lease decides when it may move to
            // a new identity of the VM (`vm_pool::on_agent_registered`: grace period,
            // never to a rival): no adoption by hostname here.
            let pool_hostname = pool_cfg
                .as_deref()
                .is_some_and(|cfg| cfg.is_pool_hostname(&info.hostname));
            let previous_ids: Vec<String> = db
                .registered_agents
                .iter()
                .filter(|(id, a)| id.as_str() != info.id && a.hostname == info.hostname)
                .filter(|_| !pool_hostname)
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
        db.agents.insert(info.id.clone(), info.clone());
        if let Some(cfg) = &pool_cfg {
            pool::on_agent_registered(&mut db, cfg, &info, now_milliseconds());
        }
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
        let pool_cfg = self.vm_pool();
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let requesting_agent = db.agents.get(agent)?.clone();
        if requesting_agent.role.is_builder() {
            return None;
        }

        if requesting_agent.role == AgentRole::VmSpawner {
            // The pool serves fresh scenes: no VmSpawner is asked for a VM.
            if pool_cfg.is_some() {
                return None;
            }
            // Fail any pending spawns whose timeout has elapsed before we look for new work.
            lifecycle::expire_pending_spawns(&mut db);
            // L3: Sort runs by priority descending so higher-priority runs get VMs first.
            let mut run_ids: Vec<String> = db
                .runs
                .iter()
                .filter(|(_, r)| r.run_state == RunState::Running)
                .map(|(id, _)| id.clone())
                .collect();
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
            pool_cfg.as_deref(),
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
            if db.runs.get(run_id.as_str()).is_some_and(|r| {
                r.run_state != RunState::Running || !r.pending_build_names.is_empty()
            }) {
                continue;
            }
            if let Some(mut task) =
                Self::get_task_from_run(&db, run_id, &requesting_agent, pool_cfg.as_deref())
            {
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
                        // This machine's own variables (its environment's) win over the run's.
                        variables: run
                            .scenario
                            .scenario
                            .merge_variables_with_lab(lab)
                            // Values earlier tasks saved, then this machine's own on top.
                            .overlay_text(&crate::services::run_variables::text_values(
                                run,
                                Some(agent),
                            ))
                            .overlay_text(&task.machine_variables)
                            .resolve_references(),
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
                db.pending_run_cleanup.remove(agent);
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

    fn take_run_cleanup(&self, agent: &str) -> bool {
        let mut db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.pending_run_cleanup.remove(agent)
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

    fn start_scenario_ignoring_fresh(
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
                ignore_fresh: true,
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
        let transient_name = format!(
            "{}{}",
            lifecycle::QUICK_RUN_PREFIX,
            crate::utils::now_milliseconds()
        );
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
                ignore_fresh: config.ignore_fresh,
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
        lifecycle::end_run(&mut db, run_id, RunState::Aborted);
        db.runs.remove(run_id);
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
        let run_ids: Vec<String> = db.runs.keys().cloned().collect();
        for run_id in run_ids {
            lifecycle::end_run(&mut db, &run_id, RunState::Aborted);
        }
        db.runs.clear();
        db.agent_runs.clear();
        db.save();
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

    fn attribute_request(&self, peer_ip: &str, request: &mock::MockRequest) -> Attribution {
        self.attribute_with(peer_ip, request, attribution::run_script)
    }

    fn mock_runs_for_agent(&self, agent: &str) -> Vec<String> {
        let db = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        db.agent_runs
            .get(agent)
            .into_iter()
            .flatten()
            .filter(|id| {
                db.runs.get(*id).is_some_and(|r| {
                    r.run_state == RunState::Running && r.scenario.mock_mode != mock::MockMode::Off
                })
            })
            .cloned()
            .collect()
    }

    fn mock_decision(
        &self,
        agent: &str,
        run_id: Option<&str>,
        request: &mock::MockRequest,
    ) -> Option<(mock::MockMode, mock::MockDecision)> {
        self.mock_decision_with(agent, run_id, request, |name| {
            self.mock_files.load(self.workspace_dir.as_deref()?, name)
        })
    }

    fn mock_patch(
        &self,
        agent: &str,
        run_id: Option<&str>,
        request: &mock::MockRequest,
        reply: &mock::UpstreamReply,
    ) -> Option<Result<(Vec<String>, mock::UpstreamReply), mock::PatchFailure>> {
        let mut guard = self.repo.db().lock().unwrap_or_else(|p| p.into_inner());
        let db = &mut *guard;
        let run_id = Self::mock_run_id(db, agent, run_id)?;
        let agent = db.agents.get(agent)?.clone();
        let run = db.runs.get_mut(&run_id)?;
        if run.scenario.mock_mode == mock::MockMode::Off {
            return None;
        }
        // Where this machine is (its lane's cursor in a per-machine scene, else the run's).
        let (scene, phase) = crate::services::progress::Cursors::of(run)
            .position_of(&agent.id)
            .unwrap_or_default();
        let ctx = mock::MockContext {
            agent: &agent,
            run_id: &run_id,
            scene,
            phase,
        };
        match mock::patch_reply(&mut run.mocks, request, &ctx, reply) {
            Ok(None) => None,
            Ok(Some(done)) => Some(Ok(done)),
            Err(failure) => Some(Err(failure)),
        }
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
                    results.push(report::task_agent_result(
                        agent_id,
                        hostname,
                        task.ignore_failure,
                        Some(result),
                    ));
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
        let mut summaries: Vec<super::RunSummary> = db
            .runs
            .iter()
            .map(|(run_id, run)| build_run_summary(run_id, run))
            .collect();
        // Finished runs leave memory minutes after archiving: list the newest archived ones
        // too, so the CLI still shows the last runs.
        if let Some(store) = &self.evidence {
            let live: std::collections::BTreeSet<&str> =
                db.runs.keys().map(|k| k.as_str()).collect();
            summaries.extend(
                store
                    .list()
                    .iter()
                    .filter(|e| !live.contains(e.run_id.as_str()))
                    .take(ARCHIVED_RUNS_LISTED)
                    .map(archived_run_summary),
            );
        }
        summaries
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
mod tests;
