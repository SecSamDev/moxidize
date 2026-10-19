use serde::{Deserialize, Serialize};

pub mod agent;
pub mod auth;
pub mod run;
pub mod user_actions;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Log {
    pub agent: String,
    pub msg: String,
}

/// Per-agent result for a single task execution.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskAgentResult {
    pub agent: String,
    pub hostname: String,
    /// "pass" | "fail" | "pending" | "ignored" (a cleanup task that failed; it does not
    /// fail the scene)
    pub status: String,
    pub error: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub duration_ms: Option<i64>,
}

/// A single task within a scene, with results from all agents.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SceneTaskReport {
    pub id: u32,
    pub action: String,
    pub phase_index: u32,
    pub is_preparation: bool,
    pub results: Vec<TaskAgentResult>,
}

/// Report for a single scene.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SceneReport {
    pub id: u32,
    pub name: String,
    /// "pass" | "fail" | "partial" | "incomplete"
    pub status: String,
    pub passed: usize,
    pub failed: usize,
    pub total: usize,
    pub tasks: Vec<SceneTaskReport>,
}

/// A scenario file the server could not load, with why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioLoadError {
    /// Path relative to the scenarios directory.
    pub file: String,
    pub message: String,
}

/// A profile as listed to users. Variable values whose name looks like a secret are masked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileSummary {
    pub name: String,
    pub description: String,
    pub extends: Vec<String>,
    pub variables: std::collections::BTreeMap<String, String>,
    /// Names only: parameter values are often credentials.
    pub parameters: Vec<String>,
}

/// Result of (re)loading the scenario files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadOutcome {
    /// Scenarios now available.
    pub loaded: usize,
    #[serde(default)]
    pub errors: Vec<ScenarioLoadError>,
    /// Every file failed, so the scenarios loaded before were kept.
    #[serde(default)]
    pub kept_previous: bool,
    /// Profiles now available.
    #[serde(default)]
    pub profiles_loaded: usize,
    /// Profile files that were skipped, with why.
    #[serde(default)]
    pub profile_errors: Vec<ScenarioLoadError>,
}

/// How one traffic expectation (`HttpRequest` / `HttpResponse` task) concluded, and the
/// exchanges it rests on. `passing_seqs` / `failing_seqs` are sequence numbers in the run's
/// traffic capture (`traffic/<agent>.jsonl` in the evidence bundle).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExpectationReport {
    pub task_id: u32,
    pub action: String,
    pub agent: String,
    /// "pass" | "fail" | "pending"
    pub status: String,
    pub message: String,
    pub matched: u32,
    pub passed: u32,
    pub failed: u32,
    pub passing_seqs: Vec<u64>,
    pub failing_seqs: Vec<u64>,
}

/// Structured report data — serializes cleanly to JSON and drives template rendering.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReportData {
    pub id: String,
    pub run_id: String,
    pub date: i64,
    pub scenario_name: String,
    /// "pass" | "fail" | "partial" | "incomplete"
    pub status: String,
    pub total_agents: usize,
    pub passed_agents: usize,
    pub scenes: Vec<SceneReport>,
    #[serde(default)]
    pub expectations: Vec<ExpectationReport>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestingReport {
    pub id: String,
    pub date: i64,
    /// Structured data — use for JSON output and template rendering.
    pub data: ReportData,
    /// Pre-rendered markdown — kept for backward compatibility with existing consumers.
    pub report: String,
}

impl TestingReport {
    pub fn add_h1(&mut self, header: &str) {
        self.report.push_str("# ");
        self.report.push_str(header);
        self.report.push_str("\n");
    }
    pub fn add_h2(&mut self, header: &str) {
        self.report.push_str("## ");
        self.report.push_str(header);
        self.report.push_str("\n");
    }
    pub fn add_h3(&mut self, header: &str) {
        self.report.push_str("### ");
        self.report.push_str(header);
        self.report.push_str("\n");
    }
    pub fn add_content(&mut self, txt: &str) {
        self.report.push_str(txt);
        self.report.push_str("\n");
    }
    pub fn add_table_header(&mut self, list: &[&str]) {
        if list.len() == 0 {
            return;
        }
        self.report.push_str("|");
        for header in list {
            self.report.push_str(header);
            self.report.push_str("|");
        }
        self.report.push_str("\n");
        self.report.push_str("|");
        for _ in list {
            self.report.push_str("-----|");
        }
        self.report.push_str("\n");
    }
    pub fn add_table_row(&mut self, list: &[&str]) {
        if list.len() == 0 {
            return;
        }
        self.report.push_str("|");
        for header in list {
            self.report.push_str(header);
            self.report.push_str("|");
        }
        self.report.push_str("\n");
    }
}
