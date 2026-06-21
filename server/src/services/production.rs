use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{
    repository::memory::{ActiveRun, MemoryRepository, PendingSpawnRequest, QueuedTriggeredRun, TriggeredScenarioExecution},
    utils::now_milliseconds,
};

use super::ServerServices;
use moxidize_core::{
    action::TestActionType,
    api::{agent::{AgentRole, ConnectAgent, Os, RoleRuntimeConfig, SoftwareVersion, SoftwareVersionReport, VmTemplate}, TestingReport},
    common::hash_params_and_actions,
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
    scenario::{EnvironmentSelector, LaboratoryAgentSlot, SceneExecutionStrategy, SceneMachineEnvironment, TestScenario},
    tasks::{AgentTask, AgentTaskResult},
};

const SPAWN_TASK_OFFSET: u32 = 1_000_000_000;
const SPAWN_TIMEOUT_MS: i64 = 120_000;
const MAX_VERSIONS_PER_REPORT: usize = 1024;
const AGENT_ROLE_PATTERNS_ENV: &str = "AGENT_ROLE_PATTERNS";
const ROLE_DEFAULT_CONFIGS_ENV: &str = "ROLE_DEFAULT_CONFIGS";

pub struct ProductionService {
    repo: MemoryRepository,
}
impl ProductionService {
    pub fn new(repo: MemoryRepository) -> Self {
        Self { repo }
    }

    fn is_server_action(action: &TestActionType) -> bool {
        matches!(action, TestActionType::HttpRequest | TestActionType::HttpResponse)
    }

    fn has_task_result(run: &ActiveRun, task_id: u32) -> bool {
        run.state
            .values()
            .any(|state| state.results.contains_key(&task_id))
    }

    fn matches_task_requirements(agent: &ConnectAgent, task: &AgentTask, lab_agent_slots: &[LaboratoryAgentSlot]) -> bool {
        if task.required_role != agent.role {
            return false;
        }
        if task.required_agent_id.as_ref().is_some_and(|required| required != &agent.id) {
            return false;
        }
        let os_matches = match &task.required_os {
            Some(os) => os == &agent.os,
            None => true,
        };
        if !os_matches {
            return false;
        }
        if !task.target_environments.is_empty()
            && !task.target_environments.iter().any(|environment| Self::matches_machine_environment(agent, environment))
        {
            return false;
        }
        if !lab_agent_slots.is_empty()
            && !lab_agent_slots.iter().any(|slot| Self::matches_agent_slot(agent, slot))
        {
            return false;
        }
        true
    }

    fn matches_agent_slot(agent: &ConnectAgent, slot: &LaboratoryAgentSlot) -> bool {
        if agent.role != slot.role {
            return false;
        }
        if slot.os.as_ref().is_some_and(|os| os != &agent.os) {
            return false;
        }
        if slot.arch.as_ref().is_some_and(|arch| arch != &agent.arch) {
            return false;
        }
        slot.tags.iter().all(|tag| {
            agent.tags.iter().any(|agent_tag| agent_tag.eq_ignore_ascii_case(tag))
        })
    }

    fn matches_machine_environment(agent: &ConnectAgent, environment: &SceneMachineEnvironment) -> bool {
        if environment.os.as_ref().is_some_and(|os| os != &agent.os) {
            return false;
        }
        if !environment.versions.is_empty()
            && (agent.os_version.is_empty()
                || !environment
                    .versions
                    .iter()
                    .any(|version| version.eq_ignore_ascii_case(&agent.os_version)))
        {
            return false;
        }
        if !environment.arch.is_empty() && !environment.arch.iter().any(|arch| arch == &agent.arch) {
            return false;
        }
        if !environment.hostname.is_empty()
            && !environment
                .hostname
                .iter()
                .any(|pattern| Self::hostname_matches_pattern(&agent.hostname, pattern))
        {
            return false;
        }
        if environment
            .exclude_hostname
            .iter()
            .any(|pattern| Self::hostname_matches_pattern(&agent.hostname, pattern))
        {
            return false;
        }
        environment.tags.iter().all(|tag| {
            agent
                .tags
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(tag))
        })
    }

    fn task_binding_allows_agent(run: &ActiveRun, task: &AgentTask, agent: &ConnectAgent) -> bool {
        if task.binding_key.is_empty() {
            return true;
        }
        match run.scene_agents.get(&task.binding_key) {
            Some(bound_agent) => bound_agent == &agent.id,
            None => true,
        }
    }

    fn bind_task_to_agent(run: &mut ActiveRun, task: &AgentTask, agent_id: &str) {
        if task.binding_key.is_empty() {
            return;
        }
        run.scene_agents
            .entry(task.binding_key.clone())
            .or_insert_with(|| agent_id.to_string());
    }

    fn rebuild_agent_queues_for_run(db: &mut crate::repository::memory::Database, run_id: &str) {
        let run = match db.runs.get(run_id) {
            Some(v) => v,
            None => return,
        };

        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.scenario.lab.as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();

        let mut queues: BTreeMap<String, VecDeque<u32>> = db
            .agents
            .keys()
            .map(|agent_id| (agent_id.clone(), VecDeque::new()))
            .collect();

        for task in &run.scenario.tasks {
            if Self::is_server_action(&task.action) {
                continue;
            }
            if Self::has_task_result(run, task.id) {
                continue;
            }

            let reserved_owner = run.reserved_tasks.get(&task.id);

            for (agent_id, agent) in &db.agents {
                if let Some(owner) = reserved_owner {
                    if owner != agent_id {
                        continue;
                    }
                } else if task.requires_fresh_machine && agent.role.is_executor() {
                    continue;
                }

                if !Self::task_binding_allows_agent(run, task, agent) {
                    continue;
                }
                if !Self::matches_task_requirements(agent, task, &lab_agent_slots) {
                    continue;
                }
                if let Some(queue) = queues.get_mut(agent_id) {
                    queue.push_back(task.id);
                }
            }
        }

        if let Some(run) = db.runs.get_mut(run_id) {
            run.agent_queues = queues;
        }
    }

    fn rebuild_all_agent_queues(db: &mut crate::repository::memory::Database) {
        let run_ids: Vec<String> = db.runs.keys().cloned().collect();
        for run_id in run_ids {
            Self::rebuild_agent_queues_for_run(db, &run_id);
        }
    }

    fn pop_task_from_queue(
        db: &mut crate::repository::memory::Database,
        run_id: &str,
        agent: &ConnectAgent,
    ) -> Option<AgentTask> {
        loop {
            let next_task_id = {
                let run = db.runs.get_mut(run_id)?;
                run.agent_queues
                    .entry(agent.id.clone())
                    .or_default()
                    .pop_front()
            }?;

            let run = db.runs.get(run_id)?;
            let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.scenario.lab.as_ref()
                .map(|l| l.agents.clone())
                .unwrap_or_default();
            let task = run
                .scenario
                .tasks
                .iter()
                .find(|task| task.id == next_task_id)?;

            if Self::is_server_action(&task.action) {
                continue;
            }
            if Self::has_task_result(run, task.id) {
                continue;
            }
            if let Some(owner) = run.reserved_tasks.get(&task.id) {
                if owner != &agent.id {
                    continue;
                }
            } else if task.requires_fresh_machine && agent.role.is_executor() {
                continue;
            }
            if !Self::task_binding_allows_agent(run, task, agent) {
                continue;
            }
            if !Self::matches_task_requirements(agent, task, &lab_agent_slots) {
                continue;
            }
            let mut task = task.clone();
            task.run_id = run_id.to_string();
            return Some(task);
        }
    }

    fn expand_agent_targeted_tasks(
        calculated: &mut crate::domains::scenario::CalculatedScenario,
        agents: &BTreeMap<String, ConnectAgent>,
    ) {
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = calculated.lab.as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();
        let original_tasks = std::mem::take(&mut calculated.tasks);
        let mut expanded = Vec::with_capacity(original_tasks.len());

        for task in original_tasks {
            match task.execution_strategy {
                SceneExecutionStrategy::Broadcast | SceneExecutionStrategy::Iterate
                    if !task.target_environments.is_empty() && task.required_role.is_executor() =>
                {
                    let mut matching_agents: Vec<&ConnectAgent> = agents
                        .values()
                        .filter(|agent| Self::matches_task_requirements(agent, &task, &lab_agent_slots))
                        .collect();
                    matching_agents.sort_by(|left, right| left.id.cmp(&right.id));

                    if matching_agents.is_empty() {
                        expanded.push(task);
                        continue;
                    }

                    for agent in matching_agents {
                        let mut clone = task.clone();
                        clone.required_agent_id = Some(agent.id.clone());
                        clone.binding_key = format!("scene:{}:agent:{}", task.scene_id, agent.id);
                        expanded.push(clone);
                    }
                }
                _ => expanded.push(task),
            }
        }

        for (index, task) in expanded.iter_mut().enumerate() {
            task.id = index as u32;
        }
        calculated.tasks = expanded;
    }

    fn build_calculated_scenario(
        scenario: &TestScenario,
        agents: &BTreeMap<String, ConnectAgent>,
        lab_id: Option<&str>,
    ) -> crate::domains::scenario::CalculatedScenario {
        let lab = lab_id.and_then(|id| scenario.get_laboratory(id));
        let mut calculated = crate::domains::scenario::CalculatedScenario::from_scenario(scenario, lab);
        Self::expand_agent_targeted_tasks(&mut calculated, agents);
        calculated
    }

    fn template_for_os(agent: &ConnectAgent, os: &Option<Os>) -> Option<String> {
        let required = os.as_ref()?;
        agent
            .capabilities
            .vm_templates
            .iter()
            .find(|v| &v.os == required)
            .map(|v| v.id.clone())
    }

    fn available_tester_for_task(db: &crate::repository::memory::Database, run: &ActiveRun, task: &AgentTask) -> bool {
        if task.requires_fresh_machine {
            return false;
        }
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.scenario.lab.as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();
        db.agents.values().any(|agent| {
            if !agent.role.is_executor() {
                return false;
            }
            Self::matches_task_requirements(agent, task, &lab_agent_slots)
        })
    }

    fn reserve_pending_spawn_for_tester(
        db: &mut crate::repository::memory::Database,
        tester: &ConnectAgent,
    ) {
        // Find run with a pending spawn matching the tester's OS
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
            action: TestActionType::SpawnVm,
            parameters,
        }
    }

    fn mark_task_failed(
        db: &mut crate::repository::memory::Database,
        run_id: &str,
        task_id: u32,
        agent: &str,
        message: String,
    ) {
        let run = match db.runs.get(run_id) {
            Some(r) => r,
            None => return,
        };
        if Self::has_task_result(run, task_id) {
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

    fn expire_pending_spawns(db: &mut crate::repository::memory::Database) {
        let now = now_milliseconds();
        // Collect expired per run to avoid borrow issues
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
                Self::mark_task_failed(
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

    fn hostname_matches_pattern(hostname: &str, pattern: &str) -> bool {
        let h = hostname.as_bytes();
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

    fn resolve_role_from_hostname(hostname: &str) -> Option<AgentRole> {
        // Format: "vmspawner-*=VmSpawner;tester-*=Tester"
        let raw = std::env::var(AGENT_ROLE_PATTERNS_ENV).ok()?;
        for entry in raw.split(';') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let mut parts = entry.splitn(2, '=');
            let pattern = parts.next()?.trim();
            let role = parts.next()?.trim();
            if pattern.is_empty() || role.is_empty() {
                continue;
            }
            if Self::hostname_matches_pattern(hostname, pattern) {
                return Some(AgentRole::from(role));
            }
        }
        None
    }

    fn resolve_role_runtime_config(role: &AgentRole) -> Option<RoleRuntimeConfig> {
        let raw = std::env::var(ROLE_DEFAULT_CONFIGS_ENV).ok()?;
        let mut configs: Vec<RoleRuntimeConfig> = serde_json::from_str(&raw).ok()?;
        configs.into_iter().find(|config| &config.role == role)
    }

    fn apply_role_runtime_config_to_agent(info: &mut ConnectAgent, config: &RoleRuntimeConfig) {
        info.role = config.role.clone();
        if !config.vm_spawn_templates.is_empty() {
            info.capabilities.vm_templates = config
                .vm_spawn_templates
                .iter()
                .map(|v| VmTemplate {
                    id: v.id.clone(),
                    os: v.os.clone(),
                    tags: v.tags.clone(),
                })
                .collect();
        }
    }

    /// Pick the next unassigned task from a specific run for a given agent, without mutating state.
    fn get_task_from_run(
        db: &crate::repository::memory::Database,
        run_id: &str,
        agent: &ConnectAgent,
    ) -> Option<AgentTask> {
        let run = db.runs.get(run_id)?;
        let lab_agent_slots: Vec<LaboratoryAgentSlot> = run.scenario.lab.as_ref()
            .map(|l| l.agents.clone())
            .unwrap_or_default();
        for task in &run.scenario.tasks {
            if Self::is_server_action(&task.action) {
                continue;
            }
            if Self::has_task_result(run, task.id) {
                continue;
            }
            if let Some(owner) = run.reserved_tasks.get(&task.id) {
                if owner != &agent.id {
                    continue;
                }
            } else if task.requires_fresh_machine && agent.role.is_executor() {
                continue;
            }
            if !Self::task_binding_allows_agent(run, task, agent) {
                continue;
            }
            if !Self::matches_task_requirements(agent, task, &lab_agent_slots) {
                continue;
            }
            let mut t = task.clone();
            t.run_id = run_id.to_string();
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
        // Immutable pass: find candidate task
        let candidate: Option<(AgentTask, String)> = {
            let run = db.runs.get(run_id)?;
            run.scenario.tasks.iter().find_map(|task| {
                if !task.required_role.is_executor() || !task.requires_fresh_machine {
                    return None;
                }
                if Self::is_server_action(&task.action) {
                    return None;
                }
                if Self::has_task_result(run, task.id) {
                    return None;
                }
                if run.reserved_tasks.contains_key(&task.id) {
                    return None;
                }
                if run.pending_spawns.contains_key(&task.id) {
                    return None;
                }
                let template_id = Self::template_for_os(spawner, &task.required_os)?;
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

    fn enqueue_trigger_run_if_new(
        db: &mut crate::repository::memory::Database,
        mut run: QueuedTriggeredRun,
    ) {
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
        // Check if an active run was already triggered for same scenario/software/version/env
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

    fn maybe_activate_next_triggered_scenario(db: &mut crate::repository::memory::Database) {
        if db.pending_trigger_runs.is_empty() {
            return;
        }
        let next = db.pending_trigger_runs.remove(0);
        let scenario = match db.scenarios.get(&next.scenario) {
            Some(v) => v.clone(),
            None => {
                log::warn!("Ignoring trigger run for unknown scenario {}", next.scenario);
                return;
            }
        };
        let mut calculated = Self::build_calculated_scenario(&scenario, &db.agents, None);
        for task in calculated.tasks.iter_mut() {
            if Self::is_server_action(&task.action) {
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
            ActiveRun {
                run_id: run_id.clone(),
                scenario: calculated,
                active_trigger_run: Some(active_trigger),
                ..Default::default()
            },
        );
    }

    fn is_within_trigger_cooldown(
        db: &crate::repository::memory::Database,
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

    fn wildcard_match(value: &str, pattern: &str) -> bool {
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

    fn evaluate_version_triggers(
        db: &mut crate::repository::memory::Database,
        versions: &[SoftwareVersion],
    ) {
        let now = now_milliseconds();
        for scenario in db.scenarios.values() {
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
                            .any(|pattern| Self::wildcard_match(&version.version, pattern.trim()))
                    {
                        continue;
                    }

                    let mut resolved_envs: Vec<EnvironmentSelector> = Vec::new();
                    for rule in &trigger.environment_matrix {
                        if Self::wildcard_match(&version.version, rule.version_pattern.trim()) {
                            for env in &rule.environments {
                                if !env.name.trim().is_empty() {
                                    resolved_envs.push(env.clone());
                                }
                            }
                        }
                    }

                    if resolved_envs.is_empty() {
                        resolved_envs.push(Self::default_environment());
                    }

                    let mut accepted_env_names: BTreeSet<String> = BTreeSet::new();
                    let cooldown_ms = trigger.cooldown.as_millis() as i64;
                    for env in resolved_envs {
                        let env_name = env.name.trim().to_ascii_lowercase();
                        if env_name.is_empty() {
                            continue;
                        }
                        if Self::is_within_trigger_cooldown(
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
                        Self::enqueue_trigger_run_if_new(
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
}
impl ServerServices for ProductionService {
    fn backup_db(&self, location: &str) -> MoxidizeResult<()> {
        let db = self.repo.db.lock().unwrap();
        db.save_as(location);
        Ok(())
    }

    fn register_new_agent(&self, mut info: ConnectAgent) {
        let mut db = self.repo.db.lock().unwrap();
        let first_registration = !db.registered_agents.contains_key(&info.id);
        if first_registration && info.role.is_executor() {
            if let Some(inferred_role) = Self::resolve_role_from_hostname(&info.hostname) {
                info.role = inferred_role;
            }
        }
        if let Some(role_config) = Self::resolve_role_runtime_config(&info.role) {
            Self::apply_role_runtime_config_to_agent(&mut info, &role_config);
        }
        if info.role.is_executor() {
            Self::reserve_pending_spawn_for_tester(&mut db, &info);
        }
        db.registered_agents.insert(info.id.clone(), info.clone());
        db.agents.insert(info.id.clone(), info);
        Self::rebuild_all_agent_queues(&mut db);
    }

    fn get_agent_role_config(&self, id: &str) -> Option<RoleRuntimeConfig> {
        let db = self.repo.db.lock().unwrap();
        let agent = db.agents.get(id)?;
        Self::resolve_role_runtime_config(&agent.role)
    }
    fn unregister_agent(&self, id: &str) {
        let mut db = self.repo.db.lock().unwrap();
        db.agents.remove(id);
        db.agent_run.remove(id);
        for run in db.runs.values_mut() {
            run.reserved_tasks.retain(|_, owner| owner != id);
            run.pending_spawns.retain(|_, pending| pending.spawner_id != id);
            run.agent_queues.remove(id);
        }
        Self::rebuild_all_agent_queues(&mut db);
    }

    fn remove_agent(&self, id: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db.lock().unwrap();
        if !db.registered_agents.contains_key(id) && !db.agents.contains_key(id) {
            return Err(MoxidizeError::Unknown);
        }

        db.registered_agents.remove(id);
        db.agents.remove(id);
        db.agent_run.remove(id);
        db.software_versions.remove(id);
        db.last_version_report.remove(id);

        let removed_binding_suffix = format!(":agent:{id}");
        for run in db.runs.values_mut() {
            run.reserved_tasks.retain(|_, owner| owner != id);
            run.pending_spawns.retain(|_, pending| pending.spawner_id != id);
            run.scene_agents.retain(|_, owner| owner != id);
            run.agent_queues.remove(id);

            for task in run.scenario.tasks.iter_mut() {
                if task.required_agent_id.as_ref().is_some_and(|required| required == id) {
                    task.required_agent_id = None;
                }
                if task.binding_key.ends_with(&removed_binding_suffix) {
                    task.binding_key = format!("scene:{}", task.scene_id);
                }
            }
        }

        Self::rebuild_all_agent_queues(&mut db);
        Ok(())
    }
    fn update_agent_task(&self, task: AgentTask) {}

    fn total_tasks_in_run(&self, run_id: &str) -> u32 {
        let db = self.repo.db.lock().unwrap();
        db.runs.get(run_id).map(|r| r.scenario.tasks.len() as u32).unwrap_or(u32::MAX).saturating_sub(1)
    }

    fn get_next_task_for_agent(&self, agent: &str) -> Option<AgentTask> {
        let mut db = self.repo.db.lock().unwrap();
        Self::maybe_activate_next_triggered_scenario(&mut db);
        Self::expire_pending_spawns(&mut db);
        Self::rebuild_all_agent_queues(&mut db);
        let requesting_agent = db.agents.get(agent)?.clone();

        // Check if agent is pinned to a run
        let pinned_run_id = db.agent_run.get(agent).cloned();

        if let Some(run_id) = &pinned_run_id {
            // Only schedule from the pinned run
            let task = Self::pop_task_from_queue(&mut db, run_id, &requesting_agent)
                .or_else(|| Self::get_task_from_run(&db, run_id, &requesting_agent));
            if let Some(mut task) = task {
                task.agent = agent.to_string();
                let rid = run_id.clone();
                if let Some(run) = db.runs.get_mut(&rid) {
                    if task.required_role.is_executor() {
                        Self::bind_task_to_agent(run, &task, agent);
                    }
                    run.reserved_tasks.insert(task.id, agent.to_string());
                    if requesting_agent.role.is_executor() {
                        run.pending_spawns.remove(&task.id);
                    }
                }
                return Some(task);
            }
            // Pinned run has no work; unpin agent so they can pick up other runs
            db.agent_run.remove(agent);
        }

        if requesting_agent.role == AgentRole::VmSpawner {
            // Spawner checks all runs for spawn work
            let run_ids: Vec<String> = db.runs.keys().cloned().collect();
            for run_id in run_ids {
                if let Some(mut spawn_task) =
                    self.maybe_spawn_for_waiting_task(&mut db, &run_id, &requesting_agent)
                {
                    spawn_task.agent = agent.to_string();
                    db.agent_run.insert(agent.to_string(), run_id);
                    return Some(spawn_task);
                }
            }
            return None;
        }

        // Not pinned: find first run with available work
        let run_ids: Vec<String> = db.runs.keys().cloned().collect();
        for run_id in &run_ids {
            if let Some(mut task) = Self::pop_task_from_queue(&mut db, run_id, &requesting_agent)
                .or_else(|| Self::get_task_from_run(&db, run_id, &requesting_agent))
            {
                task.agent = agent.to_string();
                let rid = run_id.clone();
                db.agent_run.insert(agent.to_string(), rid.clone());
                if let Some(run) = db.runs.get_mut(&rid) {
                    if task.required_role.is_executor() {
                        Self::bind_task_to_agent(run, &task, agent);
                    }
                    run.reserved_tasks.insert(task.id, agent.to_string());
                    run.pending_spawns.remove(&task.id);
                }
                return Some(task);
            }
        }
        None
    }

    fn upload_artifact(&self, name: &str, location: &str) {

    }

    fn hash_state(&self) -> u64 {
        let db = self.repo.db.lock().unwrap();
        let run = match db.runs.values().next() {
            Some(r) => r,
            None => return u64::MAX,
        };
        let scenario = match db.scenarios.get(&run.scenario.name) {
            Some(v) => v,
            None => return u64::MAX,
        };
        hash_params_and_actions(&scenario.parameters, &scenario.actions, &scenario.variables)
    }

    fn agent_log(&self, agent: String, file: String, log: String) {
        log::info!("{agent} - {file} - {log}");
    }

    fn execute_testing_scenario(&self, scenario: String) -> MoxidizeResult<String> {
        self.start_scenario_with_lab(scenario, None)
    }

    fn start_scenario_with_lab(&self, scenario: String, lab_id: Option<String>) -> MoxidizeResult<String> {
        let mut db = self.repo.db.lock().unwrap();
        let scenario_def = db.scenarios.get(&scenario).ok_or(MoxidizeError::Unknown)?.clone();
        let lab_id_str = lab_id.as_deref();
        if lab_id_str.is_some() && scenario_def.get_laboratory(lab_id_str.unwrap()).is_none() {
            return Err(MoxidizeError::Other(format!("Laboratory '{}' not found in scenario '{}'", lab_id_str.unwrap(), scenario)));
        }
        let run_id = format!("run-{}-{}", scenario, lab_id.as_deref().unwrap_or("default"));
        let calculated = Self::build_calculated_scenario(&scenario_def, &db.agents, lab_id_str);
        db.runs.insert(
            run_id.clone(),
            ActiveRun {
                run_id: run_id.clone(),
                scenario: calculated,
                active_trigger_run: None,
                ..Default::default()
            },
        );
        Self::rebuild_agent_queues_for_run(&mut db, &run_id);
        Ok(run_id)
    }

    fn start_scenario_all_labs(&self, scenario: String) -> MoxidizeResult<Vec<String>> {
        let db = self.repo.db.lock().unwrap();
        let scenario_def = db.scenarios.get(&scenario).ok_or(MoxidizeError::Unknown)?;
        let lab_ids: Vec<String> = scenario_def.laboratories.iter().map(|l| l.id.clone()).collect();
        drop(db);

        let mut run_ids = Vec::new();
        for lab_id in lab_ids {
            let run_id = self.start_scenario_with_lab(scenario.clone(), Some(lab_id))?;
            run_ids.push(run_id);
        }
        Ok(run_ids)
    }

    fn stop_run(&self, run_id: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db.lock().unwrap();
        if db.runs.remove(run_id).is_none() {
            return Err(MoxidizeError::Unknown);
        }
        db.agent_run.retain(|_, rid| rid != run_id);
        Ok(())
    }

    fn list_runs(&self) -> Vec<String> {
        let db = self.repo.db.lock().unwrap();
        db.runs.keys().cloned().collect()
    }

    fn stop_testing_scenario(&self) -> MoxidizeResult<()> {
        let mut db = self.repo.db.lock().unwrap();
        db.runs.clear();
        db.agent_run.clear();
        Ok(())
    }
    fn create_testing_scenario(&self, id: String, scenario: &str) -> MoxidizeResult<()> {
        let mut db = self.repo.db.lock().unwrap();
        if db.scenarios.contains_key(&id) {
            return Err(MoxidizeError::Other(format!("Scenario {} alredy exists", id)));
        }
        let mut scenario_base = self.get_scenario(scenario)?;
        scenario_base.name = id.to_string();
        db.scenarios.insert(id, scenario_base);
        Ok(())
    }
    fn get_testing_scenario(&self, id: &str) -> MoxidizeResult<TestScenario> {
        let db = self.repo.db.lock().unwrap();
        match db.scenarios.get(id) {
            Some(v) => Ok(v.clone()),
            None => Err(MoxidizeError::Unknown),
        }
    }

    fn get_scenario(&self, id: &str) -> MoxidizeResult<TestScenario> {
        for scenario in self.repo.scenarios.iter() {
            if scenario.name == id {
                return Ok(scenario.clone());
            }
        }
        Err(moxidize_core::err::MoxidizeError::Unknown)
    }

    fn list_testing_scenarios(&self) -> Vec<String> {
        let db = self.repo.db.lock().unwrap();
        db.scenarios.keys().map(|v| v.clone()).collect()
    }

    fn list_scenarios(&self) -> Vec<String> {
        self.repo.scenarios.iter().map(|v| v.name.clone()).collect()
    }

    fn current_scenario(&self) -> MoxidizeResult<TestScenario> {
        let db = self.repo.db.lock().unwrap();
        let run = db.runs.values().next().ok_or(MoxidizeError::Unknown)?;
        db.scenarios.get(&run.scenario.name).cloned().ok_or(MoxidizeError::Unknown)
    }

    fn set_task_as_executed(&self, task: AgentTaskResult) {
        log::info!("Task completed: {}-{}", task.agent, task.id);
        let mut db = self.repo.db.lock().unwrap();
        if task.action == TestActionType::SpawnVm {
            let target = Self::target_task_id_for_spawn_result(&db, &task);
            if let Some((target_run_id, task_id)) = target {
                if let Some(run) = db.runs.get_mut(&target_run_id) {
                    run.pending_spawns.remove(&task_id);
                    run.reserved_tasks.remove(&task_id);
                }
                if let Err(err) = &task.result {
                    Self::mark_task_failed(
                        &mut db,
                        &target_run_id,
                        task_id,
                        &task.agent,
                        format!("SpawnVm failed for task {}: {}", task_id, err),
                    );
                }
            }
        }
        let agent_id = task.agent.clone();
        let run_id_for_agent = db.agent_run.get(&agent_id).cloned();
        db.set_task(task);
        Self::rebuild_all_agent_queues(&mut db);
        // Unpin agent from run if all tasks are done
        if let Some(run_id) = run_id_for_agent {
            let all_done = db.runs.get(&run_id).map(|run| {
                run.scenario.tasks.iter().all(|t| {
                    Self::is_server_action(&t.action) || Self::has_task_result(run, t.id)
                })
            }).unwrap_or(false);
            if all_done {
                db.agent_run.retain(|_, rid| rid != &run_id);
            }
        }
    }

    fn remote_server(&self) -> MoxidizeResult<String> {
        let db = self.repo.db.lock().unwrap();
        let run = db.runs.values().next().ok_or(MoxidizeError::Other("No active run".into()))?;
        let rs = match &run.scenario.remote_server {
            Some(v) => v.clone(),
            None => return Err(MoxidizeError::Unknown),
        };
        Ok(rs)
    }

    fn agent_from_ip(&self, ip: &str) -> MoxidizeResult<ConnectAgent> {
        let db = self.repo.db.lock().unwrap();
        for (_, agent) in &db.agents {
            if agent.ip == ip {
                return Ok(agent.clone());
            }
        }
        Err(MoxidizeError::Unknown)
    }

    fn generate_report(&self) -> MoxidizeResult<TestingReport> {
        let db = self.repo.db.lock().unwrap();
        let run = db.runs.values().next().ok_or(MoxidizeError::Unknown)?;
        let scenario = &run.scenario;
        let state = &run.state;
        let mut ret = TestingReport {
            date: now_milliseconds(),
            id: scenario.name.clone(),
            report: String::with_capacity(4096),
        };
        ret.add_h1(&scenario.name);
        ret.add_content("");
        let mut id = 0;
        let mut last_scene: i32 = -1;
        let agents_total = state.len();
        let mut scene_ok = BTreeSet::new();
        for agent in state.keys() {
            scene_ok.insert(agent);
        }
        for task in &scenario.tasks {
            let task_type: &str = (&task.action).into();
            let task_id = task.id.to_string();
            if task.scene_id as i32 != last_scene {
                if last_scene >= 0 {
                    ret.add_content("\n</details>\n");
                    ret.add_content(&format!("**Resume {}/{}**", scene_ok.len(), agents_total));
                }
                last_scene = task.scene_id as i32;
                match scenario.scenes.get(&(last_scene as u32)) {
                    Some(v) => ret.add_h2(&v),
                    None => ret.add_h2("Unknown scene"),
                };
                ret.add_content("\n<details>\n<summary>Show test</summary>\n");
                ret.add_table_header(&["ID", "State", "Action", "Agent", "Hostname", "Error"]);
                scene_ok = BTreeSet::new();
                for agent in state.keys() {
                    scene_ok.insert(agent);
                }
            }
            for (agent, agent_state) in state.iter() {
                let hostname = db
                    .agents
                    .get(agent.as_str())
                    .map(|v| v.hostname.clone())
                    .unwrap_or_default();
                let (row_state, msg) = match agent_state.results.get(&id).map(|v| v.result.clone()) {
                    Some(v) => match v {
                        Ok(_) => ("✅", String::new()),
                        Err(e) => {
                            scene_ok.remove(agent);
                            ("❌", e.to_string())
                        }
                    },
                    None => {
                        scene_ok.remove(agent);
                        ("🕔", "Execution Pending".into())
                    }
                };
                ret.add_table_row(&[
                    task_id.as_str(),
                    row_state,
                    task_type,
                    agent.as_str(),
                    &hostname,
                    msg.as_str(),
                ]);
                id += 1;
            }
        }
        ret.add_content("\n</details>\n");
        ret.add_content(&format!("**Resume {}/{} {}**", scene_ok.len(), agents_total, if scene_ok.len() == agents_total {"✅"} else {"❌"}));
        Ok(ret)
    }

    fn list_agents(&self) -> Vec<String> {
        let db = self.repo.db.lock().unwrap();
        db.registered_agents.keys().map(|v| v.to_string()).collect()
    }

    fn report_agent_versions(&self, agent: &str, report: SoftwareVersionReport) -> MoxidizeResult<Vec<SoftwareVersion>> {
        let mut db = self.repo.db.lock().unwrap();
        let last_seen_id = db.last_version_report.get(agent).copied().unwrap_or_default();
        if report.report_id <= last_seen_id {
            return Ok(Vec::new());
        }

        db.last_version_report.insert(agent.to_string(), report.report_id);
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
        Self::evaluate_version_triggers(&mut db, &accepted);
        Ok(accepted)
    }
}

#[cfg(test)]
mod tst {
    use std::sync::{Arc, Mutex};

    use moxidize_core::{
        action::TestActionType,
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os, SoftwareVersion, SoftwareVersionReport, VmTemplate},
        err::MoxidizeError,
        parameters::{TestParameter, TestParameters},
        scenario::TestScenario,
        tasks::{AgentTask, AgentTaskResult},
    };

    use crate::{domains::scenario::CalculatedScenario, repository::memory::{ActiveRun, Database}};

    use super::{ProductionService, ServerServices};

    const TEST_RUN_ID: &str = "test-run";

    fn mk_service(tasks: Vec<AgentTask>) -> ProductionService {
        let db = Arc::new(Mutex::new(Database::default()));
        {
            let mut db_guard = db.lock().unwrap();
            db_guard.runs.insert(TEST_RUN_ID.to_string(), ActiveRun {
                run_id: TEST_RUN_ID.to_string(),
                scenario: CalculatedScenario {
                    name: "test".into(),
                    remote_server: None,
                    scenes: Default::default(),
                    tasks,
                    scenario: TestScenario::default(),
                },
                ..Default::default()
            });
        }
        let scenarios = Arc::new(Vec::<TestScenario>::new());
        ProductionService::new(crate::repository::memory::MemoryRepository::new(&db, &scenarios))
    }

    fn mk_task(id: u32, requires_fresh_machine: bool) -> AgentTask {
        AgentTask {
            id,
            run_id: TEST_RUN_ID.to_string(),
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
            action: TestActionType::Install,
            parameters: TestParameters::new(),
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
            },
        });

        let task = service.get_next_task_for_agent("spawner-1").unwrap();
        assert_eq!(task.action, TestActionType::SpawnVm);
        assert_eq!(task.required_role, AgentRole::VmSpawner);
    }

    #[test]
    fn should_reserve_pending_spawn_task_for_new_tester() {
        let service = mk_service(vec![mk_task(3, true)]);
        {
            let mut db = service.repo.db.lock().unwrap();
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

        let db = service.repo.db.lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        assert_eq!(run.reserved_tasks.get(&3).map(|v| v.as_str()), Some("tester-new"));
        assert!(!run.pending_spawns.contains_key(&3));
    }

    #[test]
    fn should_fail_task_when_pending_spawn_times_out() {
        let service = mk_service(vec![mk_task(4, true)]);
        {
            let mut db = service.repo.db.lock().unwrap();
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
            },
        });

        assert!(service.get_next_task_for_agent("spawner-1").is_none());
        let db = service.repo.db.lock().unwrap();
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
            let mut db = service.repo.db.lock().unwrap();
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

        let db = service.repo.db.lock().unwrap();
        let run = db.runs.get(TEST_RUN_ID).unwrap();
        assert!(!run.pending_spawns.contains_key(&5));
        let state = run.state.get("spawner-1").unwrap();
        let result = state.results.get(&5).unwrap();
        assert!(result.result.is_err());
    }

    #[test]
    fn should_assign_tasks_in_queue_order_for_single_agent() {
        let service = mk_service(vec![mk_task(10, false), mk_task(11, false), mk_task(12, false)]);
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
            action: TestActionType::Install,
            parameters: TestParameters::new(),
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

        let db = service.repo.db.lock().unwrap();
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
            let mut db = service.repo.db.lock().unwrap();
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

        let db = service.repo.db.lock().unwrap();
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

        let db = service.repo.db.lock().unwrap();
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
        let scenarios = Arc::new(Vec::<TestScenario>::new());
        let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(&db, &scenarios));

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

        let db = service.repo.db.lock().unwrap();
        assert_eq!(db.triggered_scenarios.len(), 1);
        assert_eq!(db.triggered_scenarios[0].scenario, "Triggered Scenario");
        assert_eq!(db.triggered_scenarios[0].environments, vec!["windows-lts".to_string()]);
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
                let scenarios = Arc::new(Vec::<TestScenario>::new());
                let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(&db, &scenarios));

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

                let db = service.repo.db.lock().unwrap();
                assert!(db.runs.values().any(|r| r.active_trigger_run.is_some()));
                assert!(db.pending_trigger_runs.is_empty());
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
                let scenarios = Arc::new(Vec::<TestScenario>::new());
                let service = ProductionService::new(crate::repository::memory::MemoryRepository::new(&db, &scenarios));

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

                let db = service.repo.db.lock().unwrap();
                assert_eq!(db.triggered_scenarios.len(), 1);
                assert_eq!(db.pending_trigger_runs.len(), 1);
            }
}
