use std::collections::BTreeMap;

use moxidize_core::{
    action::TestActionType,
    api::agent::{AgentRole, ConnectAgent, Os, RoleRuntimeConfig, VmTemplate},
    scenario::{
        LaboratoryAgentSlot, SceneExecutionStrategy, SceneMachineEnvironment, TestScenario,
    },
    tasks::AgentTask,
};

use crate::repository::memory::ActiveRun;

const AGENT_ROLE_PATTERNS_ENV: &str = "AGENT_ROLE_PATTERNS";
const ROLE_DEFAULT_CONFIGS_ENV: &str = "ROLE_DEFAULT_CONFIGS";

pub(crate) fn is_server_action(action: &TestActionType) -> bool {
    matches!(
        action,
        TestActionType::HttpRequest
            | TestActionType::HttpResponse
            | TestActionType::HttpMock
            | TestActionType::HttpMockClear
    )
}

/// Server actions that watch traffic, as opposed to the ones that change how it is answered.
pub(super) fn is_expectation(action: &TestActionType) -> bool {
    matches!(
        action,
        TestActionType::HttpRequest | TestActionType::HttpResponse
    )
}

pub(crate) fn has_task_result(run: &ActiveRun, task_id: u32) -> bool {
    run.state
        .values()
        .any(|state| state.results.contains_key(&task_id))
}

pub(crate) fn matches_task_requirements(
    agent: &ConnectAgent,
    task: &AgentTask,
    lab_agent_slots: &[LaboratoryAgentSlot],
) -> bool {
    if task.required_role != agent.role {
        return false;
    }
    if task
        .required_agent_id
        .as_ref()
        .is_some_and(|required| required != &agent.id)
    {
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
        && !task
            .target_environments
            .iter()
            .any(|environment| matches_machine_environment(agent, environment))
    {
        return false;
    }
    if !lab_agent_slots.is_empty()
        && !lab_agent_slots
            .iter()
            .any(|slot| matches_agent_slot(agent, slot))
    {
        return false;
    }
    true
}

pub(super) fn matches_agent_slot(agent: &ConnectAgent, slot: &LaboratoryAgentSlot) -> bool {
    if agent.role != slot.role {
        return false;
    }
    if slot.os.as_ref().is_some_and(|os| os != &agent.os) {
        return false;
    }
    if slot.arch.as_ref().is_some_and(|arch| arch != &agent.arch) {
        return false;
    }
    if !slot.hostname.is_empty()
        && !slot
            .hostname
            .iter()
            .any(|pattern| hostname_matches_pattern(&agent.hostname, pattern))
    {
        return false;
    }
    slot.tags.iter().all(|tag| {
        agent
            .tags
            .iter()
            .any(|agent_tag| agent_tag.eq_ignore_ascii_case(tag))
    })
}

pub(super) fn matches_machine_environment(
    agent: &ConnectAgent,
    environment: &SceneMachineEnvironment,
) -> bool {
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
            .any(|pattern| hostname_matches_pattern(&agent.hostname, pattern))
    {
        return false;
    }
    if environment
        .exclude_hostname
        .iter()
        .any(|pattern| hostname_matches_pattern(&agent.hostname, pattern))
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

pub(super) fn task_binding_allows_agent(
    run: &ActiveRun,
    task: &AgentTask,
    agent: &ConnectAgent,
) -> bool {
    if task.binding_key.is_empty() {
        return true;
    }
    match run.scene_agents.get(&task.binding_key) {
        Some(bound_agent) => bound_agent == &agent.id,
        None => true,
    }
}

pub(super) fn bind_task_to_agent(run: &mut ActiveRun, task: &AgentTask, agent_id: &str) {
    if task.binding_key.is_empty() {
        return;
    }
    run.scene_agents
        .entry(task.binding_key.clone())
        .or_insert_with(|| agent_id.to_string());
}

pub(super) fn hostname_matches_pattern(hostname: &str, pattern: &str) -> bool {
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

pub(super) fn resolve_role_from_hostname(hostname: &str) -> Option<AgentRole> {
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
        if hostname_matches_pattern(hostname, pattern) {
            return Some(AgentRole::from(role));
        }
    }
    None
}

pub(super) fn resolve_role_runtime_config(role: &AgentRole) -> Option<RoleRuntimeConfig> {
    let raw = std::env::var(ROLE_DEFAULT_CONFIGS_ENV).ok()?;
    let configs: Vec<RoleRuntimeConfig> = serde_json::from_str(&raw).ok()?;
    configs.into_iter().find(|config| &config.role == role)
}

pub(super) fn apply_role_runtime_config_to_agent(
    info: &mut ConnectAgent,
    config: &RoleRuntimeConfig,
) {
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

pub(super) fn template_for_os(agent: &ConnectAgent, os: &Option<Os>) -> Option<String> {
    let required = os.as_ref()?;
    agent
        .capabilities
        .vm_templates
        .iter()
        .find(|v| &v.os == required)
        .map(|v| v.id.clone())
}

/// Computes how many agents a `Percentage(pct)` task should target out of
/// `total` matching agents: `ceil(total * pct / 100)`, minimum 1 whenever
/// `total > 0` and `pct > 0`.
pub(super) fn select_percentage_agent_count(total: usize, pct: u8) -> usize {
    if total == 0 || pct == 0 {
        return 0;
    }
    let count = (total * pct as usize).div_ceil(100);
    count.max(1).min(total)
}

/// Collects every agent matching `task`'s requirements, in the `BTreeMap`'s
/// natural (agent-id-sorted) iteration order.
fn collect_matching_agents<'a>(
    agents: &'a BTreeMap<String, ConnectAgent>,
    task: &AgentTask,
    lab_agent_slots: &[LaboratoryAgentSlot],
) -> Vec<&'a ConnectAgent> {
    agents
        .values()
        .filter(|agent| matches_task_requirements(agent, task, lab_agent_slots))
        .collect()
}

/// Clones `task` once per agent in `matching_agents`, binding each clone to
/// its agent, and appends the results to `expanded`.
fn push_agent_bound_tasks(
    task: &AgentTask,
    matching_agents: Vec<&ConnectAgent>,
    lanes: bool,
    expanded: &mut Vec<AgentTask>,
) {
    // On a VM pool, each machine's copy of a fresh broadcast (or percentage) scene is a lane
    // of its own, unless the scene asks for lock-step (`per_machine: false`).
    let lane = lanes
        && task.per_machine
        && task.requires_fresh_machine
        && matches!(
            task.execution_strategy,
            SceneExecutionStrategy::Broadcast | SceneExecutionStrategy::Percentage(_)
        );
    for agent in matching_agents {
        let mut clone = task.clone();
        clone.required_agent_id = Some(agent.id.clone());
        clone.binding_key = format!("scene:{}:agent:{}", task.scene_id, agent.id);
        clone.machine_variables = machine_variables_for(agent, &task.target_environments);
        clone.lane = lane;
        expanded.push(clone);
    }
}

/// The variables of the first environment `agent` matches (none when there is no match or
/// the environment has none): what this machine's copy of a task adds to the run's variables.
pub(super) fn machine_variables_for(
    agent: &ConnectAgent,
    environments: &[SceneMachineEnvironment],
) -> std::collections::BTreeMap<String, String> {
    environments
        .iter()
        .find(|environment| matches_machine_environment(agent, environment))
        .map(|environment| environment.variables.clone())
        .unwrap_or_default()
}

/// Expands `Broadcast`/`Iterate`/`Percentage` tasks into one copy per matching agent.
/// With a VM pool (its config and the pool VMs' registered agents, running or not),
/// the copies of a fresh scene go to the pool VMs, one lease each, and the copies of
/// any other scene to the agents whose hostname is not a pool VM's.
pub(super) fn expand_agent_targeted_tasks(
    calculated: &mut crate::domains::scenario::CalculatedScenario,
    agents: &BTreeMap<String, ConnectAgent>,
    pool: Option<(
        &BTreeMap<String, ConnectAgent>,
        &crate::services::vm_pool::PoolConfig,
    )>,
    rng: &mut impl rand::Rng,
) {
    let regular: BTreeMap<String, ConnectAgent>;
    let (fresh_agents, other_agents) = match pool {
        Some((pool_agents, cfg)) => {
            regular = agents
                .iter()
                .filter(|(_, a)| !cfg.is_pool_hostname(&a.hostname))
                .map(|(id, a)| (id.clone(), a.clone()))
                .collect();
            (pool_agents, &regular)
        }
        None => (agents, agents),
    };
    let lab_agent_slots: Vec<LaboratoryAgentSlot> = calculated.lab_slots();
    let original_tasks = std::mem::take(&mut calculated.tasks);
    let mut expanded = Vec::with_capacity(original_tasks.len());

    for task in original_tasks {
        let agents = if task.requires_fresh_machine {
            fresh_agents
        } else {
            other_agents
        };
        match task.execution_strategy {
            SceneExecutionStrategy::Broadcast | SceneExecutionStrategy::Iterate
                if !task.target_environments.is_empty() && task.required_role.is_executor() =>
            {
                let mut matching_agents = collect_matching_agents(agents, &task, &lab_agent_slots);
                if matching_agents.is_empty() {
                    expanded.push(task);
                    continue;
                }
                matching_agents.sort_by(|left, right| left.id.cmp(&right.id));

                push_agent_bound_tasks(&task, matching_agents, pool.is_some(), &mut expanded);
            }
            SceneExecutionStrategy::Percentage(pct)
                if !task.target_environments.is_empty() && task.required_role.is_executor() =>
            {
                use rand::seq::SliceRandom;

                let mut matching_agents = collect_matching_agents(agents, &task, &lab_agent_slots);
                if matching_agents.is_empty() {
                    expanded.push(task);
                    continue;
                }

                // No pre-shuffle sort here: `shuffle` immediately discards
                // any input ordering, so sorting first would be wasted work.
                let select_count = select_percentage_agent_count(matching_agents.len(), pct);
                matching_agents.shuffle(rng);
                matching_agents.truncate(select_count);
                matching_agents.sort_by(|left, right| left.id.cmp(&right.id));

                push_agent_bound_tasks(&task, matching_agents, pool.is_some(), &mut expanded);
            }
            _ => expanded.push(task),
        }
    }

    for (index, task) in expanded.iter_mut().enumerate() {
        task.id = index as u32;
    }
    calculated.tasks = expanded;
}

pub(super) fn build_calculated_scenario(
    scenario: &TestScenario,
    db: &crate::repository::memory::Database,
    lab_id: Option<&str>,
    pool: Option<&crate::services::vm_pool::PoolConfig>,
) -> crate::domains::scenario::CalculatedScenario {
    let lab = lab_id.and_then(|id| scenario.get_laboratory(id));
    let mut calculated = crate::domains::scenario::CalculatedScenario::from_scenario(scenario, lab);
    if pool.is_none() {
        // Preparation and cleanup follow a fresh scene onto its machine only with a VM
        // pool. On the VmSpawner path the spawned VM takes them through the `scene:N`
        // binding as non-fresh tasks, and a fresh one would never be given to it.
        for task in calculated.tasks.iter_mut().filter(|t| t.preparation) {
            task.requires_fresh_machine = false;
        }
    }
    let pool_agents = pool.map(|cfg| crate::services::vm_pool::pool_agents(db, cfg));
    expand_agent_targeted_tasks(
        &mut calculated,
        &db.agents,
        pool_agents.as_ref().zip(pool),
        &mut rand::thread_rng(),
    );
    calculated
}

#[cfg(test)]
mod tst {
    use super::*;
    use moxidize_core::api::agent::{AgentCapabilities, Arch};
    use moxidize_core::scenario::SceneMachineEnvironment;

    fn make_agent(id: &str, hostname: &str) -> ConnectAgent {
        ConnectAgent {
            id: id.into(),
            hostname: hostname.into(),
            os: Os::Linux,
            arch: Arch::X64,
            ip: "1.2.3.4".into(),
            os_version: String::new(),
            tags: Vec::new(),
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        }
    }

    // ── hostname_matches_pattern ──────────────────────────────────────────────

    #[test]
    fn a_lab_slot_can_pick_machines_by_hostname() {
        let slot = LaboratoryAgentSlot {
            role: AgentRole::RunExecutor,
            hostname: vec!["TestCentos7".into(), "testoracle*7".into()],
            ..Default::default()
        };
        assert!(matches_agent_slot(&make_agent("1", "testcentos7"), &slot));
        assert!(matches_agent_slot(
            &make_agent("2", "TestOracleLinux7"),
            &slot
        ));
        assert!(!matches_agent_slot(&make_agent("3", "TestCentos8"), &slot));
        assert!(!matches_agent_slot(
            &make_agent("4", "TestOracleLinux8"),
            &slot
        ));
        let any = LaboratoryAgentSlot {
            role: AgentRole::RunExecutor,
            ..Default::default()
        };
        assert!(matches_agent_slot(&make_agent("5", "whatever"), &any));
    }

    #[test]
    fn exact_match() {
        assert!(hostname_matches_pattern("host1", "host1"));
        assert!(!hostname_matches_pattern("host2", "host1"));
    }

    #[test]
    fn wildcard_prefix() {
        assert!(hostname_matches_pattern("web01", "web*"));
        assert!(hostname_matches_pattern("webserver", "web*"));
        assert!(!hostname_matches_pattern("db01", "web*"));
    }

    #[test]
    fn wildcard_suffix() {
        assert!(hostname_matches_pattern("db-prod", "*prod"));
        assert!(!hostname_matches_pattern("db-staging", "*prod"));
    }

    #[test]
    fn wildcard_matches_any() {
        assert!(hostname_matches_pattern("anything", "*"));
        assert!(hostname_matches_pattern("", "*"));
    }

    #[test]
    fn empty_pattern_matches_empty_hostname_only() {
        assert!(hostname_matches_pattern("", ""));
        assert!(!hostname_matches_pattern("host", ""));
    }

    // ── matches_machine_environment ───────────────────────────────────────────

    #[test]
    fn empty_environment_matches_any_agent() {
        let agent = make_agent("a", "host");
        let env = SceneMachineEnvironment::default();
        assert!(matches_machine_environment(&agent, &env));
    }

    #[test]
    fn os_filter_matches_and_rejects() {
        let agent = make_agent("a", "host");
        let mut env = SceneMachineEnvironment::default();
        env.os = Some(Os::Linux);
        assert!(matches_machine_environment(&agent, &env));
        env.os = Some(Os::Windows);
        assert!(!matches_machine_environment(&agent, &env));
    }

    #[test]
    fn exclude_hostname_rejects_matching_agent() {
        let agent = make_agent("a", "web01");
        let mut env = SceneMachineEnvironment::default();
        env.exclude_hostname = vec!["web*".into()];
        assert!(!matches_machine_environment(&agent, &env));
    }

    #[test]
    fn hostname_filter_accepts_only_matching() {
        let agent = make_agent("a", "web01");
        let mut env = SceneMachineEnvironment::default();
        env.hostname = vec!["web*".into()];
        assert!(matches_machine_environment(&agent, &env));
        let other = make_agent("b", "db01");
        assert!(!matches_machine_environment(&other, &env));
    }

    #[test]
    fn tags_filter_requires_all_tags() {
        let mut agent = make_agent("a", "host");
        agent.tags = vec!["prod".into(), "eu".into()];
        let mut env = SceneMachineEnvironment::default();
        env.tags = vec!["prod".into()];
        assert!(matches_machine_environment(&agent, &env));
        env.tags = vec!["prod".into(), "us".into()];
        assert!(!matches_machine_environment(&agent, &env));
    }

    // ── expand_agent_targeted_tasks (Percentage strategy) ─────────────────────

    fn make_agents(count: usize) -> BTreeMap<String, ConnectAgent> {
        (0..count)
            .map(|i| {
                let id = format!("agent-{i}");
                (id.clone(), make_agent(&id, &format!("host-{i}")))
            })
            .collect()
    }

    fn make_percentage_task(pct: u8) -> moxidize_core::tasks::AgentTask {
        moxidize_core::tasks::AgentTask {
            execution_strategy: SceneExecutionStrategy::Percentage(pct),
            target_environments: vec![SceneMachineEnvironment::default()],
            ..Default::default()
        }
    }

    #[test]
    fn should_select_correct_agent_count_for_percentage_strategy() {
        use rand::{rngs::StdRng, SeedableRng};

        let agents = make_agents(10);
        let mut calculated = crate::domains::scenario::CalculatedScenario {
            tasks: vec![make_percentage_task(30)],
            ..Default::default()
        };
        let mut rng = StdRng::seed_from_u64(42);

        expand_agent_targeted_tasks(&mut calculated, &agents, None, &mut rng);

        assert_eq!(calculated.tasks.len(), 3);
        let ids: std::collections::BTreeSet<_> = calculated
            .tasks
            .iter()
            .map(|t| {
                t.required_agent_id
                    .clone()
                    .expect("task must be bound to an agent")
            })
            .collect();
        assert_eq!(
            ids.len(),
            3,
            "each selected task must target a distinct agent"
        );
    }

    #[test]
    fn should_select_at_least_one_agent_for_nonzero_percentage_of_small_fleet() {
        use rand::{rngs::StdRng, SeedableRng};

        let agents = make_agents(3);
        let mut calculated = crate::domains::scenario::CalculatedScenario {
            tasks: vec![make_percentage_task(10)],
            ..Default::default()
        };
        let mut rng = StdRng::seed_from_u64(1);

        expand_agent_targeted_tasks(&mut calculated, &agents, None, &mut rng);

        assert_eq!(calculated.tasks.len(), 1);
    }
}
