mod agent;
pub mod proxy;
mod user;

#[cfg(test)]
mod proxy_test;

use actix_web::{web, HttpResponse};
pub use agent::*;
use moxidize_core::err::MoxidizeError;
pub use proxy::proxy_config;
use std::collections::BTreeMap;
pub use user::*;

/// Newtype wrapper so actix handlers can return `Result<_, ServerError>` and get
/// correct HTTP status codes automatically (orphan rule: can't impl foreign trait
/// for foreign type directly).
#[derive(Debug)]
pub struct ServerError(pub MoxidizeError);

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl From<MoxidizeError> for ServerError {
    fn from(e: MoxidizeError) -> Self {
        ServerError(e)
    }
}

impl actix_web::ResponseError for ServerError {
    fn status_code(&self) -> actix_web::http::StatusCode {
        match &self.0 {
            MoxidizeError::NotFound(_) => actix_web::http::StatusCode::NOT_FOUND,
            MoxidizeError::InvalidInput(_) => actix_web::http::StatusCode::BAD_REQUEST,
            MoxidizeError::Unauthorized(_) => actix_web::http::StatusCode::UNAUTHORIZED,
            MoxidizeError::Timeout(_) => actix_web::http::StatusCode::REQUEST_TIMEOUT,
            MoxidizeError::Io(_) | MoxidizeError::Other(_) | MoxidizeError::Unknown => {
                actix_web::http::StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }

    fn error_response(&self) -> HttpResponse {
        HttpResponse::build(self.status_code())
            .json(serde_json::json!({ "error": self.0.to_string() }))
    }
}

pub fn config(cfg: &mut web::ServiceConfig) {
    agent_config(cfg);
    user_config(cfg);
    proxy_config(cfg);
    cfg.route("/health", web::get().to(health));
    cfg.route("/metrics", web::get().to(metrics));
}

async fn health() -> HttpResponse {
    HttpResponse::Ok().json(serde_json::json!({"status": "ok"}))
}

/// Prometheus histogram bucket upper bounds (in seconds).
const HISTO_LES: [f64; 11] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

#[derive(Default)]
struct HistoGroup {
    /// Cumulative observation count per bucket (index matches HISTO_LES).
    counts: [u64; 11],
    sum: f64,
    total: u64,
}

impl HistoGroup {
    fn observe(&mut self, secs: f64) {
        for (i, &le) in HISTO_LES.iter().enumerate() {
            if secs <= le {
                self.counts[i] += 1;
            }
        }
        self.sum += secs;
        self.total += 1;
    }
}

fn error_kind_str(e: &MoxidizeError) -> &'static str {
    match e {
        MoxidizeError::Other(_) => "Other",
        MoxidizeError::NotFound(_) => "NotFound",
        MoxidizeError::InvalidInput(_) => "InvalidInput",
        MoxidizeError::Timeout(_) => "Timeout",
        MoxidizeError::Unauthorized(_) => "Unauthorized",
        MoxidizeError::Io(_) => "Io",
        MoxidizeError::Unknown => "Unknown",
    }
}

async fn metrics(state: web::Data<crate::state::ServerState>) -> HttpResponse {
    let db = state.services.db_snapshot();
    let now_ms = crate::utils::now_milliseconds();

    // --- basic gauges/counters (existing) ---
    let active_runs = db.runs.len();
    let connected_agents = db.agents.len();
    let registered_agents = db.registered_agents.len();
    let completed_runs: usize = db
        .runs
        .values()
        .filter(|r| {
            r.run_state == crate::repository::memory::RunState::Completed
                || r.run_state == crate::repository::memory::RunState::Failed
        })
        .count();
    let total_tasks: usize = db.runs.values().map(|r| r.scenario.tasks.len()).sum();
    let completed_tasks: usize = db
        .runs
        .values()
        .map(|r| r.state.values().map(|s| s.results.len()).sum::<usize>())
        .sum();

    // --- task duration histograms and failure counters ---
    // key: (action_type_label, result_label) where result_label = "ok" or "error_<Kind>"
    let mut duration_groups: BTreeMap<(String, String), HistoGroup> = BTreeMap::new();
    // key: (action_type_label, error_kind)
    let mut failure_counts: BTreeMap<(String, String), u64> = BTreeMap::new();

    for run in db.runs.values() {
        for scene_state in run.state.values() {
            for result in scene_state.results.values() {
                let secs = (result.end - result.start).max(0) as f64 / 1000.0;
                let action_label: &str = (&result.action).into();
                let (result_label, opt_error_kind) = match &result.result {
                    Ok(()) => ("ok".to_string(), None),
                    Err(e) => {
                        let kind = error_kind_str(e);
                        (format!("error_{kind}"), Some(kind))
                    }
                };
                duration_groups
                    .entry((action_label.to_string(), result_label))
                    .or_default()
                    .observe(secs);
                if let Some(kind) = opt_error_kind {
                    *failure_counts
                        .entry((action_label.to_string(), kind.to_string()))
                        .or_default() += 1;
                }
            }
        }
    }

    let mut body = format!(
        "# HELP moxidize_active_runs Number of currently active test runs\n\
         # TYPE moxidize_active_runs gauge\n\
         moxidize_active_runs {active_runs}\n\
         # HELP moxidize_connected_agents Number of currently connected agents\n\
         # TYPE moxidize_connected_agents gauge\n\
         moxidize_connected_agents {connected_agents}\n\
         # HELP moxidize_registered_agents Total registered agent identities\n\
         # TYPE moxidize_registered_agents gauge\n\
         moxidize_registered_agents {registered_agents}\n\
         # HELP moxidize_completed_runs Total runs that reached Completed or Failed state\n\
         # TYPE moxidize_completed_runs counter\n\
         moxidize_completed_runs {completed_runs}\n\
         # HELP moxidize_total_tasks Total tasks across all active runs\n\
         # TYPE moxidize_total_tasks gauge\n\
         moxidize_total_tasks {total_tasks}\n\
         # HELP moxidize_completed_tasks Tasks with a recorded result across all active runs\n\
         # TYPE moxidize_completed_tasks gauge\n\
         moxidize_completed_tasks {completed_tasks}\n",
    );

    // histogram
    if !duration_groups.is_empty() {
        body.push_str(
            "# HELP moxidize_task_duration_seconds Task execution time in seconds\n\
             # TYPE moxidize_task_duration_seconds histogram\n",
        );
        for ((action, result), group) in &duration_groups {
            for (i, &le) in HISTO_LES.iter().enumerate() {
                body.push_str(&format!(
                    "moxidize_task_duration_seconds_bucket{{action_type=\"{action}\",result=\"{result}\",le=\"{le}\"}} {}\n",
                    group.counts[i]
                ));
            }
            body.push_str(&format!(
                "moxidize_task_duration_seconds_bucket{{action_type=\"{action}\",result=\"{result}\",le=\"+Inf\"}} {}\n",
                group.total
            ));
            body.push_str(&format!(
                "moxidize_task_duration_seconds_sum{{action_type=\"{action}\",result=\"{result}\"}} {:.6}\n",
                group.sum
            ));
            body.push_str(&format!(
                "moxidize_task_duration_seconds_count{{action_type=\"{action}\",result=\"{result}\"}} {}\n",
                group.total
            ));
        }
    }

    // failure counter
    if !failure_counts.is_empty() {
        body.push_str(
            "# HELP moxidize_task_failures_total Total failed task executions by action type and error kind\n\
             # TYPE moxidize_task_failures_total counter\n",
        );
        for ((action, error_kind), count) in &failure_counts {
            body.push_str(&format!(
                "moxidize_task_failures_total{{action_type=\"{action}\",error_kind=\"{error_kind}\"}} {count}\n"
            ));
        }
    }

    // per-agent heartbeat age
    let heartbeat_entries: Vec<(String, f64)> = db
        .agent_last_seen
        .iter()
        .map(|(agent_id, &last_ms)| {
            let age_secs = (now_ms - last_ms).max(0) as f64 / 1000.0;
            (agent_id.clone(), age_secs)
        })
        .collect();
    if !heartbeat_entries.is_empty() {
        body.push_str(
            "# HELP moxidize_agent_heartbeat_age_seconds Seconds since the agent last sent any message\n\
             # TYPE moxidize_agent_heartbeat_age_seconds gauge\n",
        );
        for (agent_id, age_secs) in heartbeat_entries {
            body.push_str(&format!(
                "moxidize_agent_heartbeat_age_seconds{{agent_id=\"{agent_id}\"}} {age_secs:.3}\n"
            ));
        }
    }

    HttpResponse::Ok()
        .content_type("text/plain; version=0.0.4")
        .body(body)
}
