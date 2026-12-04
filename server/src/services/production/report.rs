use super::*;

/// The state key under which the server files the results of the tasks it resolves itself.
const SERVER_AGENT: &str = "server";

impl ProductionService {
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

            // A task counts for the agent it is pinned to and for any agent that reported it:
            // another VM's copy of a broadcast task, or the server's own entry, is not "pending".
            let hostname_of = |agent: &str| {
                db.agents
                    .get(agent)
                    .map(|v| v.hostname.clone())
                    .unwrap_or_default()
            };
            // A server action (a mock rule, say) is resolved by the server itself and filed under
            // `server`: the VM it was pinned to has nothing to report.
            let resolved_by_server = matching::is_server_action(&task.action)
                && state
                    .get(SERVER_AGENT)
                    .is_some_and(|s| s.results.contains_key(&task.id));
            for (agent, agent_state) in state.iter() {
                let pinned = task.required_agent_id.as_deref() == Some(agent.as_str())
                    && !resolved_by_server;
                let reported = agent_state.results.contains_key(&task.id);
                if !(pinned || reported) {
                    continue;
                }
                task_report.results.push(task_agent_result(
                    agent,
                    hostname_of(agent),
                    task.ignore_failure,
                    agent_state.results.get(&task.id),
                ));
            }
            if task_report.results.is_empty() {
                // Nobody ran it (yet): one pending row keeps it counted against the scene.
                let owner = task.required_agent_id.clone().unwrap_or_default();
                task_report.results.push(task_agent_result(
                    &owner,
                    hostname_of(&owner),
                    task.ignore_failure,
                    None,
                ));
            }

            scene_entry.tasks.push(task_report);
        }

        // Compute per-scene pass/fail over the agents that had work in the scene, and track
        // which agents passed every scene. A task nobody ran (`agent` empty) fails its scene.
        let mut participants: BTreeSet<String> = BTreeSet::new();
        let mut global_failing: BTreeSet<String> = BTreeSet::new();
        let mut unassigned_failed = false;
        for scene in scene_map.values_mut() {
            let mut scene_agents: BTreeSet<String> = BTreeSet::new();
            let mut scene_ok: BTreeSet<String> = BTreeSet::new();
            let mut scene_unassigned_failed = false;
            for task in &scene.tasks {
                for r in &task.results {
                    let ok = r.status == "pass" || r.status == "ignored";
                    // The server and "nobody" are not machines: they only count against the scene.
                    if r.agent.is_empty() || r.agent == SERVER_AGENT {
                        scene_unassigned_failed |= !ok;
                        continue;
                    }
                    scene_agents.insert(r.agent.clone());
                    if ok {
                        scene_ok.insert(r.agent.clone());
                    }
                }
            }
            // An agent passes the scene only when none of its tasks failed.
            for task in &scene.tasks {
                for r in &task.results {
                    if !r.agent.is_empty()
                        && r.agent != SERVER_AGENT
                        && r.status != "pass"
                        && r.status != "ignored"
                    {
                        scene_ok.remove(&r.agent);
                    }
                }
            }
            scene.passed = scene_ok.len();
            scene.total = scene_agents.len();
            scene.failed = scene.total - scene.passed;
            scene.status = if scene_unassigned_failed {
                if scene.passed == 0 { "fail" } else { "partial" }.to_string()
            } else if scene.passed == scene.total {
                "pass".to_string()
            } else if scene.passed == 0 {
                "fail".to_string()
            } else {
                "partial".to_string()
            };
            unassigned_failed |= scene_unassigned_failed;
            for agent in &scene_agents {
                if !scene_ok.contains(agent) {
                    global_failing.insert(agent.clone());
                }
            }
            participants.extend(scene_agents);
        }

        let agents_total = participants.len();
        let passed_agents = participants.difference(&global_failing).count();
        let overall_status = if unassigned_failed && passed_agents == 0 {
            "fail"
        } else if unassigned_failed {
            "partial"
        } else if passed_agents == agents_total {
            "pass"
        } else if passed_agents == 0 {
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
}

/// How one agent's result of a task shows in the report and in the task listing, so the
/// two cannot disagree: a failed cleanup (`ignore_failure`) is `ignored`, not `fail`.
/// `None`, an agent that has not reported, is `pending`.
pub(super) fn task_agent_result(
    agent: &str,
    hostname: String,
    ignore_failure: bool,
    result: Option<&AgentTaskResult>,
) -> TaskAgentResult {
    let Some(r) = result else {
        return TaskAgentResult {
            agent: agent.to_string(),
            hostname,
            status: "pending".to_string(),
            error: None,
            start_ms: None,
            end_ms: None,
            duration_ms: None,
        };
    };
    let (status, error) = match &r.result {
        Ok(_) => ("pass", None),
        // A failed cleanup is reported but does not fail the scene.
        Err(e) if ignore_failure => ("ignored", Some(e.to_string())),
        Err(e) => ("fail", Some(e.to_string())),
    };
    TaskAgentResult {
        agent: agent.to_string(),
        hostname,
        status: status.to_string(),
        error,
        start_ms: (r.start > 0).then_some(r.start),
        end_ms: (r.end > 0).then_some(r.end),
        duration_ms: (r.start > 0 && r.end > 0).then(|| r.end - r.start),
    }
}
