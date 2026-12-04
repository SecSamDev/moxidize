//! Where the tasks of a run may start.
//!
//! An ordinary task starts when its `(scene, phase)` is the front of the run's pending queue:
//! every machine finishes a phase before any starts the next. The copies of a *per-machine*
//! scene (`AgentTask::lane`, a fresh broadcast on a VM pool) move on their own instead: a lane
//! task starts when it is the front of *its machine's* unresolved lane tasks, so a machine that
//! is done can release its VM and a waiting one take it, within one run. Two rules keep the
//! order sensible:
//! - a lane never starts before the ordinary tasks of an earlier scene are done;
//! - an ordinary task still waits for every earlier task, lanes included.

use std::collections::BTreeMap;

use moxidize_core::tasks::AgentTask;

use crate::{repository::memory::ActiveRun, services::production::has_task_result};

/// The cursors of one run at one moment (build once, ask for every task).
#[derive(Debug, Clone, Default)]
pub struct Cursors {
    /// The front of the run's pending queue: where ordinary tasks are.
    global: Option<(u32, u32)>,
    /// Per machine (agent id), the `(scene, phase)` of its first unresolved lane task.
    lanes: BTreeMap<String, (u32, u32)>,
    /// The first scene with an unresolved task that is not part of a lane.
    barrier_scene: Option<u32>,
}

/// The machine whose cursor a lane task follows: the agent id its binding key
/// (`scene:<n>:agent:<id>`) was cut for. The key keeps that id in every scene, while
/// `required_agent_id` is rewritten when a VM's agent re-enrols under a new id mid-run, so the
/// key is what keeps one machine one lane.
fn lane_machine(task: &AgentTask) -> Option<&str> {
    if !task.lane {
        return None;
    }
    task.binding_key
        .split_once(":agent:")
        .map(|(_, id)| id)
        .or(task.required_agent_id.as_deref())
}

impl Cursors {
    pub fn of(run: &ActiveRun) -> Self {
        let mut lanes: BTreeMap<String, (u32, u32)> = BTreeMap::new();
        let mut barrier_scene: Option<u32> = None;
        let mut oldest: Option<(u32, u32)> = None;
        for task in run
            .scenario
            .tasks
            .iter()
            .filter(|t| !has_task_result(run, t.id))
        {
            let at = (task.scene_id, task.phase_index);
            oldest = Some(oldest.map_or(at, |o| o.min(at)));
            match lane_machine(task) {
                Some(machine) => {
                    let cursor = lanes.entry(machine.to_string()).or_insert(at);
                    *cursor = (*cursor).min(at);
                }
                None => {
                    barrier_scene =
                        Some(barrier_scene.map_or(task.scene_id, |b| b.min(task.scene_id)));
                }
            }
        }
        // The pending queue is the fast path; runs from before it existed fall back to a scan.
        let global = run
            .pending_queue
            .first()
            .map(|&(scene, phase, _)| (scene, phase))
            .or(oldest);
        Self {
            global,
            lanes,
            barrier_scene,
        }
    }

    /// The front of the run's pending queue.
    pub fn global(&self) -> Option<(u32, u32)> {
        self.global
    }

    /// Whether `task` may start now.
    pub fn is_open(&self, task: &AgentTask) -> bool {
        match lane_machine(task) {
            None => self.global == Some((task.scene_id, task.phase_index)),
            Some(machine) => {
                self.barrier_scene.map_or(true, |b| b >= task.scene_id)
                    && self.lanes.get(machine) == Some(&(task.scene_id, task.phase_index))
            }
        }
    }

    /// Where `agent` is: its lane's cursor, else the run's. (A machine that re-enrolled under a
    /// new id is not found by it and reads the run's.)
    pub fn position_of(&self, agent: &str) -> Option<(u32, u32)> {
        self.lanes.get(agent).copied().or(self.global)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::tasks::AgentTask;

    fn task(id: u32, scene: u32, phase: u32, machine: &str, lane: bool) -> AgentTask {
        AgentTask {
            id,
            scene_id: scene,
            phase_index: phase,
            lane,
            binding_key: if lane {
                format!("scene:{scene}:agent:{machine}")
            } else {
                format!("scene:{scene}")
            },
            required_agent_id: lane.then(|| machine.to_string()),
            ..Default::default()
        }
    }

    fn run_of(tasks: Vec<AgentTask>) -> ActiveRun {
        ActiveRun {
            pending_queue: tasks
                .iter()
                .map(|t| (t.scene_id, t.phase_index, t.id))
                .collect(),
            scenario: crate::domains::scenario::CalculatedScenario {
                tasks,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn finish(run: &mut ActiveRun, id: u32) {
        let t = run
            .scenario
            .tasks
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .clone();
        run.pending_queue.remove(&(t.scene_id, t.phase_index, t.id));
        run.state
            .entry("m".into())
            .or_default()
            .results
            .insert(id, moxidize_core::tasks::AgentTaskResult::from(t));
    }

    fn open(run: &ActiveRun) -> Vec<u32> {
        let c = Cursors::of(run);
        run.scenario
            .tasks
            .iter()
            .filter(|t| !has_task_result(run, t.id) && c.is_open(t))
            .map(|t| t.id)
            .collect()
    }

    #[test]
    fn a_lock_step_run_opens_one_phase_at_a_time() {
        let mut run = run_of(vec![
            task(0, 0, 0, "a", false),
            task(1, 0, 0, "b", false),
            task(2, 0, 1, "a", false),
        ]);
        assert_eq!(open(&run), vec![0, 1]);
        finish(&mut run, 0);
        assert_eq!(open(&run), vec![1]);
        finish(&mut run, 1);
        assert_eq!(open(&run), vec![2]);
    }

    #[test]
    fn each_lane_moves_on_its_own_and_a_later_scene_waits_for_every_lane() {
        // Machines a and b, two phases each, then an ordinary scene.
        let mut run = run_of(vec![
            task(0, 0, 0, "a", true),
            task(1, 0, 1, "a", true),
            task(2, 0, 0, "b", true),
            task(3, 0, 1, "b", true),
            task(4, 1, 0, "x", false),
        ]);
        assert_eq!(open(&run), vec![0, 2]);
        finish(&mut run, 0);
        assert_eq!(
            open(&run),
            vec![1, 2],
            "a is on phase 2 while b is still on phase 1"
        );
        finish(&mut run, 1);
        assert_eq!(
            open(&run),
            vec![2],
            "a is done; the ordinary scene waits for b"
        );
        finish(&mut run, 2);
        finish(&mut run, 3);
        assert_eq!(open(&run), vec![4]);
    }

    #[test]
    fn a_lane_does_not_pass_the_ordinary_tasks_of_an_earlier_scene() {
        let mut run = run_of(vec![
            task(0, 0, 0, "x", false),
            task(1, 1, 0, "a", true),
            task(2, 1, 0, "b", true),
        ]);
        assert_eq!(open(&run), vec![0]);
        finish(&mut run, 0);
        assert_eq!(open(&run), vec![1, 2]);
    }

    #[test]
    fn a_machine_that_re_enrols_under_a_new_id_stays_one_lane() {
        let mut run = run_of(vec![task(0, 0, 0, "a", true), task(1, 1, 0, "a", true)]);
        // The pool rewrote the first scene's pin to the new id; the second scene still has the old one.
        run.scenario.tasks[0].required_agent_id = Some("a-new".into());
        assert_eq!(
            open(&run),
            vec![0],
            "scene 1 waits for scene 0 on the same machine"
        );
        finish(&mut run, 0);
        assert_eq!(open(&run), vec![1]);
    }
}
