use crate::services::{evidence::RunIndexEntry, production::archived_run_summary};
use moxidize_core::api::run::RunState;

fn entry(status: &str) -> RunIndexEntry {
    RunIndexEntry {
        run_id: "r1".into(),
        scenario: "smoke".into(),
        status: status.into(),
        archived_ms: 9_000,
        created_ms: 1_000,
        duration_ms: 4_000,
        tasks_passed: 3,
        tasks_failed: 1,
        ..Default::default()
    }
}

#[test]
fn an_archived_run_is_listed_as_finished_with_its_finish_time() {
    let s = archived_run_summary(&entry("fail"));
    assert_eq!(s.state, RunState::Failed);
    assert_eq!(s.completed_at, Some(5_000));
    assert_eq!((s.total_tasks, s.pending_tasks), (4, 0));
    assert_eq!(
        archived_run_summary(&entry("pass")).state,
        RunState::Completed
    );
    assert_eq!(
        archived_run_summary(&entry("incomplete")).state,
        RunState::Aborted
    );
}

#[test]
fn an_archived_run_without_timing_falls_back_to_the_archive_time() {
    let mut e = entry("pass");
    e.created_ms = 0;
    assert_eq!(archived_run_summary(&e).completed_at, Some(9_000));
}
