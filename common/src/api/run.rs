use serde::{Deserialize, Serialize};

/// Lifecycle state of an `ActiveRun`. Shared over the wire between server and user CLI.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Running,
    Completed,
    Failed,
    Aborted,
}

/// Brief summary (task counts) for a run — used by both the REST API and the
/// user-facing WebSocket protocol.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunSummary {
    pub run_id: String,
    pub scenario: String,
    pub total_tasks: usize,
    pub completed_tasks: usize,
    pub pending_tasks: usize,
    pub state: RunState,
}
