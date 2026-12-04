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
    /// Millisecond timestamp when the run was created (0 from servers that do not send it).
    #[serde(default)]
    pub started_at: i64,
    /// Millisecond timestamp when the run reached Completed/Failed/Aborted; `None` while it
    /// is running (and from servers that do not send it).
    #[serde(default)]
    pub completed_at: Option<i64>,
    /// User who started the run; `None` for version triggers.
    #[serde(default)]
    pub started_by: Option<String>,
    /// Profiles applied to the run.
    #[serde(default)]
    pub profiles: Vec<String>,
    /// `requires_fresh_machine` was ignored for this run.
    #[serde(default)]
    pub ignore_fresh: bool,
}
