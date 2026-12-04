use super::*;

impl ProductionService {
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
    pub(crate) fn record_result(
        db: &mut crate::repository::memory::Database,
        mut task: AgentTaskResult,
    ) {
        log::info!("Task completed: {}-{}", task.agent, task.id);
        // Saved values go to the run, never into the stored result (a secret must not sit in
        // two places). The result is only accepted from the agent the task was reserved for.
        let outputs = std::mem::take(&mut task.outputs);
        if task.action == TestActionType::SpawnVm {
            let target = Self::target_task_id_for_spawn_result(db, &task);
            if let Some((target_run_id, task_id)) = target {
                if let Some(run) = db.runs.get_mut(&target_run_id) {
                    run.pending_spawns.remove(&task_id);
                    run.reserved_tasks.remove(&task_id);
                }
                match &task.result {
                    Err(err) => lifecycle::mark_task_failed(
                        db,
                        &target_run_id,
                        task_id,
                        &task.agent,
                        format!("SpawnVm failed for task {}: {}", task_id, err),
                    ),
                    Ok(()) => Self::record_spawned_vm(db, &target_run_id, &task),
                }
            }
        }
        let agent_id = task.agent.clone();
        let task_id = task.id;
        let task_failed = task.result.is_err();
        let task_error_msg = task.result.as_ref().err().map(|e| e.to_string());
        // Task ids restart at 0 in every run, so the run comes from the result
        // itself, never from a search over the reservations of all runs.
        let run_id_for_task: Option<String> = db
            .runs
            .contains_key(&task.run_id)
            .then(|| task.run_id.clone());
        let reserved_for_sender = run_id_for_task
            .as_ref()
            .and_then(|r| db.runs.get(r))
            .is_none_or(|run| {
                run.reserved_tasks
                    .get(&task.id)
                    .is_none_or(|owner| owner == &task.agent)
            });
        let sender = task.agent.clone();
        db.set_task(task);
        if !outputs.is_empty() && reserved_for_sender {
            if let Some(run) = run_id_for_task.as_ref().and_then(|r| db.runs.get_mut(r)) {
                crate::services::run_variables::store(run, outputs, &sender, task_id);
            }
        }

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
                    lifecycle::end_run(db, run_id, crate::repository::memory::RunState::Failed);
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
                let target = if any_failed {
                    crate::repository::memory::RunState::Failed
                } else {
                    crate::repository::memory::RunState::Completed
                };
                log::info!("Run {} finished with state {:?}", run_id, target);
                lifecycle::end_run(db, &run_id, target);
            }
        }
        if let Some(runs) = db.agent_runs.get(&agent_id) {
            if runs.is_empty() {
                db.agent_runs.remove(&agent_id);
            }
        }
        db.save();
    }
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
    pub(super) fn start_run(
        &self,
        scenario: String,
        lab_id: Option<String>,
        opts: RunOptions,
    ) -> MoxidizeResult<String> {
        let pool_cfg = self.vm_pool();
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
        if opts.ignore_fresh {
            let cleared = clear_fresh_machine(&mut scenario_def);
            log::info!(
                "Run of '{}' ignores requires_fresh_machine ({} scene(s) affected)",
                scenario_def.name,
                cleared
            );
        }
        if pool_cfg.is_none() {
            let spread = fresh_scenes_on_several_machines(&scenario_def);
            if !spread.is_empty() {
                return Err(MoxidizeError::InvalidInput(format!(
                    "Scenario '{}': scene(s) {} have requires_fresh_machine with a strategy that runs on several machines; that needs a VM pool (MOXIDIZE_PROXMOX_*). Use a singleton scene, or run with --ignore-fresh.",
                    scenario_def.name,
                    spread
                        .iter()
                        .map(|n| format!("'{n}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        let pool_agents: Vec<ConnectAgent> = pool_cfg
            .as_deref()
            .map(|cfg| pool::pool_agents(&db, cfg).into_values().collect())
            .unwrap_or_default();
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
                    .chain(pool_agents.iter())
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
                .chain(pool_agents.iter())
                .filter(|a| a.role.is_executor())
                .map(|a| a.os.clone())
                .collect();
            let variables = scenario_def
                .merge_variables_with_lab(scenario_def.get_laboratory(lab_id_str.unwrap_or("")));
            let in_store = |name: &str| crate::paths::find_in_workspace(dir, name).is_some();
            let mut missing = crate::domains::scenario::missing_files(
                &scenario_def,
                &merged_params,
                &variables,
                &lab_files,
                &oses,
                in_store,
            );
            missing.extend(crate::domains::scenario::missing_machine_files(
                &scenario_def,
                &merged_params,
                &variables,
                &lab_files,
                in_store,
            ));
            if !missing.is_empty() {
                return Err(MoxidizeError::InvalidInput(format!(
                    "Scenario '{}' cannot start, upload these files first:\n{}",
                    scenario_def.name,
                    missing.join("\n")
                )));
            }
        }

        let run_id = lifecycle::unique_run_id_where(
            &lifecycle::run_id_base(&scenario, lab_id.as_deref(), chrono::Utc::now()),
            |id| {
                db.runs.contains_key(id)
                    || self
                        .evidence
                        .as_ref()
                        .is_some_and(|store| store.is_archived(id))
            },
        );
        let calculated = matching::build_calculated_scenario(
            &scenario_def,
            &db,
            lab_id_str,
            pool_cfg.as_deref(),
        );
        if let Some(cfg) = pool_cfg.as_deref() {
            let unexpanded = unexpanded_fresh_scenes(&calculated);
            if !unexpanded.is_empty() {
                let never: Vec<String> = cfg
                    .vms
                    .iter()
                    .filter(|vm| pool::pool_agent(&db, vm).is_none())
                    .map(|vm| format!("{}:{}", vm.vmid, vm.hostname))
                    .collect();
                return Err(MoxidizeError::InvalidInput(format!(
                    "Scenario '{}': scene(s) {} run on every matching pool VM, but no pool VM whose agent has registered matches them{}. Start each VM of MOXIDIZE_PROXMOX_VMS once so its agent registers, or check the scene's targets.",
                    scenario_def.name,
                    unexpanded.join(", "),
                    if never.is_empty() {
                        String::new()
                    } else {
                        format!(" (never registered: {})", never.join(", "))
                    }
                )));
            }
        }
        let clashes =
            crate::services::run_variables::collisions(&scenario_def, calculated.lab.as_ref());
        if !clashes.is_empty() {
            return Err(MoxidizeError::InvalidInput(format!(
                "Scenario '{}' saves {} with `capture`, but a variable, profile value or built-in with that name already exists",
                scenario_def.name,
                clashes.join(", ")
            )));
        }
        let mut http_problems = moxidize_core::scenario_check::http_call_problems(&scenario_def);
        http_problems.extend(moxidize_core::scenario_check::http_call_unresolved(
            &scenario_def,
            &moxidize_core::scenario_check::defined_variable_names(
                &scenario_def,
                calculated.lab.as_ref(),
            ),
        ));
        if !http_problems.is_empty() {
            return Err(MoxidizeError::InvalidInput(format!(
                "Scenario '{}' has invalid HttpCall actions:\n{}",
                scenario_def.name,
                http_problems.join("\n")
            )));
        }
        let mock_problems = crate::domains::scenario::mock_problems(&scenario_def, &calculated);
        if !mock_problems.is_empty() {
            return Err(MoxidizeError::InvalidInput(format!(
                "Scenario '{}' has invalid mock settings:\n{}",
                scenario_def.name,
                mock_problems.join("\n")
            )));
        }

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
                ignore_fresh: opts.ignore_fresh,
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
