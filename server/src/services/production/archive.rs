//! Writing a finished run's evidence bundle (see `services::evidence`).
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

use moxidize_core::{api::ReportData, err::MoxidizeError};

use super::ProductionService;
use crate::{
    repository::memory::{Database, RunState},
    services::{
        capture::redact::{redact_json_credentials, scrub_json, DEFAULT_REDACT_JSON_KEYS},
        evidence::{compute_stats, traffic_markdown, EvidenceStore, RunIndexEntry},
    },
    utils::now_milliseconds,
};

fn is_terminal(state: &RunState) -> bool {
    matches!(
        state,
        RunState::Completed | RunState::Failed | RunState::Aborted
    )
}

/// Values of credential-like keys anywhere in the run (profile variables, scenario
/// parameters, overrides), for scrubbing text that is not structured: an application
/// often prints the key it was given in its own log.
pub(super) fn run_secrets(run: &crate::repository::memory::ActiveRun) -> Vec<String> {
    let mut value = serde_json::to_value(run).unwrap_or_default();
    let keys: Vec<String> = DEFAULT_REDACT_JSON_KEYS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut paths, mut secrets) = (Vec::new(), Vec::new());
    redact_json_credentials(&mut value, &keys, "run", &mut paths, &mut secrets);
    secrets.extend(crate::services::run_variables::secret_values(run));
    secrets
        .into_iter()
        .filter(|s| s.chars().count() >= crate::services::capture::redact::MIN_SCRUB_LEN)
        .collect()
}

/// The run as JSON with secrets replaced by fingerprints: scenario parameters often
/// carry an API key, and bundles get shared.
pub(super) fn redacted_run_json(run: &crate::repository::memory::ActiveRun) -> Vec<u8> {
    let mut value = serde_json::to_value(run).unwrap_or_default();
    let keys: Vec<String> = DEFAULT_REDACT_JSON_KEYS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut paths, mut secrets) = (Vec::new(), Vec::new());
    redact_json_credentials(&mut value, &keys, "run", &mut paths, &mut secrets);
    secrets.extend(crate::services::run_variables::secret_values(run));
    // A secret repeated under another key (a variable holding the same value).
    let secrets: Vec<String> = secrets
        .into_iter()
        .filter(|s| s.chars().count() >= crate::services::capture::redact::MIN_SCRUB_LEN)
        .collect();
    scrub_json(&mut value, "run", &secrets, &mut paths);
    serde_json::to_vec_pretty(&value).unwrap_or_default()
}

fn xml_escape(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

/// JUnit XML for the run: one test case per task result and per expectation, so any
/// CI or report viewer can show the run next to the fast harness's `junit.xml`.
pub(super) fn junit_xml(data: &ReportData, duration_ms: i64) -> String {
    let mut cases = String::new();
    let (mut total, mut failures, mut skipped) = (0, 0, 0);
    for scene in &data.scenes {
        for task in &scene.tasks {
            for r in &task.results {
                total += 1;
                let secs = r.duration_ms.unwrap_or(0) as f64 / 1000.0;
                let name = format!("{}#{} @ {}", task.action, task.id, r.hostname);
                cases.push_str(&format!(
                    "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.3}\"",
                    xml_escape(&scene.name),
                    xml_escape(&name),
                    secs
                ));
                match r.status.as_str() {
                    "pass" => cases.push_str("/>\n"),
                    // Passes, with the reason kept for whoever reads the log.
                    "ignored" => cases.push_str(&format!(
                        ">\n      <system-out>cleanup failed (ignored): {}</system-out>\n    </testcase>\n",
                        xml_escape(r.error.as_deref().unwrap_or("failed"))
                    )),
                    "fail" => {
                        failures += 1;
                        cases.push_str(&format!(
                            ">\n      <failure message=\"{}\"/>\n    </testcase>\n",
                            xml_escape(r.error.as_deref().unwrap_or("failed"))
                        ));
                    }
                    _ => {
                        skipped += 1;
                        cases.push_str(">\n      <skipped/>\n    </testcase>\n");
                    }
                }
            }
        }
    }
    for e in &data.expectations {
        total += 1;
        cases.push_str(&format!(
            "    <testcase classname=\"expectations\" name=\"{}\" time=\"0\"",
            xml_escape(&format!("{}#{} @ {}", e.action, e.task_id, e.agent))
        ));
        match e.status.as_str() {
            "pass" => cases.push_str("/>\n"),
            "fail" => {
                failures += 1;
                cases.push_str(&format!(
                    ">\n      <failure message=\"{}\"/>\n    </testcase>\n",
                    xml_escape(&e.message)
                ));
            }
            _ => {
                skipped += 1;
                cases.push_str(">\n      <skipped/>\n    </testcase>\n");
            }
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites>\n  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" skipped=\"{}\" time=\"{:.3}\">\n{}  </testsuite>\n</testsuites>\n",
        xml_escape(&data.scenario_name),
        total,
        failures,
        skipped,
        duration_ms as f64 / 1000.0,
        cases
    )
}

fn report_html(data: &ReportData, entry: &RunIndexEntry) -> String {
    use crate::services::evidence::html_escape as h;
    let cls = |s: &str| match s {
        "pass" => "pass",
        "fail" => "fail",
        _ => "other",
    };
    let mut scenes = String::new();
    for scene in &data.scenes {
        scenes.push_str(&format!(
            "<h2>{} <span class=\"{}\">{}</span></h2><table><tr><th>Task</th><th>Machine</th><th>Result</th><th>Time</th><th>Error</th></tr>",
            h(&scene.name),
            cls(&scene.status),
            h(&scene.status)
        ));
        for task in &scene.tasks {
            for r in &task.results {
                scenes.push_str(&format!(
                    "<tr><td>{}#{}</td><td>{}</td><td class=\"{}\">{}</td><td>{:.1}s</td><td>{}</td></tr>",
                    h(&task.action),
                    task.id,
                    h(&r.hostname),
                    cls(&r.status),
                    h(&r.status),
                    r.duration_ms.unwrap_or(0) as f64 / 1000.0,
                    h(r.error.as_deref().unwrap_or(""))
                ));
            }
        }
        scenes.push_str("</table>");
    }
    let mut expectations = String::new();
    if !data.expectations.is_empty() {
        expectations.push_str("<h2>Expectations</h2><table><tr><th>Check</th><th>Agent</th><th>Result</th><th>Detail</th></tr>");
        for e in &data.expectations {
            expectations.push_str(&format!(
                "<tr><td>{}#{}</td><td>{}</td><td class=\"{}\">{}</td><td>{}</td></tr>",
                h(&e.action),
                e.task_id,
                h(&e.agent),
                cls(&e.status),
                h(&e.status),
                h(&e.message)
            ));
        }
        expectations.push_str("</table>");
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{id}</title><style>\
body{{font:14px system-ui,sans-serif;margin:2rem;color:#222}}table{{border-collapse:collapse}}\
td,th{{border:1px solid #ccc;padding:4px 10px;text-align:left}}.pass{{color:#0a7d2c;font-weight:600}}\
.fail{{color:#b3261e;font-weight:600}}.other{{color:#8a6d00}}</style></head><body>\
<p><a href=\"../index.html\">All runs</a></p><h1>{scenario} <span class=\"{c}\">{status}</span></h1>\
<p>Run {id}{lab}, {dur:.1}s, trigger: {trigger}{profiles}</p>{scenes}{expectations}</body></html>\n",
        id = h(&entry.run_id),
        scenario = h(&entry.scenario),
        c = cls(&entry.status),
        status = h(&entry.status),
        lab = entry
            .lab
            .as_deref()
            .map(|l| format!(", lab {}", h(l)))
            .unwrap_or_default(),
        dur = entry.duration_ms as f64 / 1000.0,
        trigger = h(entry.trigger_version.as_deref().unwrap_or(&entry.trigger)),
        profiles = match crate::services::evidence::profiles_text(entry) {
            t if t.is_empty() => String::new(),
            t => format!(", profiles: {}", h(&t)),
        },
    )
}

/// Byte count of every `*.log` file in `dir`, to mark where a run's share of the logs begins.
pub(super) fn log_sizes(dir: &Path) -> BTreeMap<String, u64> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return BTreeMap::new();
    };
    read.flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".log"))
        .filter_map(|e| {
            Some((
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().ok()?.len(),
            ))
        })
        .collect()
}

/// Longest log excerpt kept per file; the end of a long one is what explains a failure.
const MAX_LOG_EXCERPT: u64 = 4 * 1024 * 1024;

/// Lines an idle agent writes every few seconds; they would bury the run.
fn is_idle_line(line: &str) -> bool {
    line.contains("No task to execute. Waiting...")
}

/// The log files of the run's agents, cut to what was appended since the run started.
fn log_excerpts(
    dir: &Path,
    agents: &[String],
    start: &BTreeMap<String, u64>,
    secrets: &[String],
) -> Vec<(String, Vec<u8>)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut out = Vec::new();
    for (name, size) in log_sizes(dir) {
        let belongs = agents.iter().any(|a| {
            let stem = format!("agent-{}", crate::services::evidence::safe_component(a));
            name == format!("{stem}.log") || name.starts_with(&format!("{stem}-task-"))
        });
        let from = start.get(&name).copied().unwrap_or(0);
        if !belongs || size <= from {
            continue;
        }
        let from = from.max(size.saturating_sub(MAX_LOG_EXCERPT));
        let Ok(mut file) = std::fs::File::open(dir.join(&name)) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(from)).is_err()
            || file.take(size - from).read_to_end(&mut bytes).is_err()
        {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        let kept: String = text
            .lines()
            .filter(|l| !is_idle_line(l))
            .map(|l| format!("{l}\n"))
            .collect();
        // The key a product logs about itself must not travel with the evidence.
        let kept = crate::services::capture::redact::scrub_text(&kept, secrets).unwrap_or(kept);
        if !kept.is_empty() {
            out.push((format!("logs/{name}"), kept.into_bytes()));
        }
    }
    out
}

/// Largest upload copied into a bundle; bigger ones are listed in `uploads/SKIPPED.txt`.
const MAX_UPLOAD_IN_BUNDLE: u64 = 25 * 1024 * 1024;

/// What agents uploaded during the run (`<uploads>/<run>/*`), as bundle entries.
fn upload_entries(uploads: &Path, run_id: &str) -> Vec<(String, Vec<u8>)> {
    let dir = uploads.join(crate::services::evidence::safe_component(run_id));
    let Ok(read) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut skipped = String::new();
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > MAX_UPLOAD_IN_BUNDLE {
            skipped.push_str(&format!("{name}\t{} bytes\n", meta.len()));
        } else if let Ok(bytes) = std::fs::read(entry.path()) {
            out.push((format!("uploads/{name}"), bytes));
        }
    }
    if !skipped.is_empty() {
        out.push(("uploads/SKIPPED.txt".to_string(), skipped.into_bytes()));
    }
    out
}

/// What a run's bundle needs from the database, copied out so the files can be written
/// after the lock is released.
pub(super) struct PreparedArchive {
    run_id: String,
    report: moxidize_core::api::TestingReport,
    run_json: Vec<u8>,
    /// Credential values to scrub from log excerpts.
    secrets: Vec<String>,
    log_start: BTreeMap<String, u64>,
    duration_ms: i64,
    /// The index entry as far as the database knows it; the traffic adds the rest.
    entry: RunIndexEntry,
}

/// The part of archiving that reads the database. Cheap: no file is touched.
fn prepare_archive(db: &Database, run_id: &str) -> Result<PreparedArchive, String> {
    let report = ProductionService::build_report(db, Some(run_id))
        .map_err(|e: MoxidizeError| e.to_string())?;
    let run = db.runs.get(run_id).ok_or("run vanished")?;

    let mut agents: Vec<String> = run
        .state
        .keys()
        .filter(|k| k.as_str() != "server")
        .cloned()
        .collect();
    // Agents that took part without reporting a result yet (a run stopped early).
    for (agent, runs) in &db.agent_runs {
        if runs.contains(run_id) && !agents.contains(agent) {
            agents.push(agent.clone());
        }
    }

    let (mut tasks_passed, mut tasks_failed) = (0, 0);
    for r in report
        .data
        .scenes
        .iter()
        .flat_map(|s| &s.tasks)
        .flat_map(|t| &t.results)
    {
        match r.status.as_str() {
            "pass" | "ignored" => tasks_passed += 1,
            "fail" => tasks_failed += 1,
            _ => {}
        }
    }
    let end_ms = run.completed_at.unwrap_or_else(now_milliseconds);
    let duration_ms = if run.created_at > 0 {
        (end_ms - run.created_at).max(0)
    } else {
        0
    };
    let entry = RunIndexEntry {
        run_id: run_id.to_string(),
        scenario: run
            .source_scenario
            .clone()
            .unwrap_or_else(|| run.scenario.name.clone()),
        status: report.data.status.clone(),
        archived_ms: now_milliseconds(),
        agents,
        exchanges: 0,
        lab: run.scenario.lab_id.clone(),
        profiles: run.profiles.clone(),
        values: run.profile_values.clone(),
        trigger: if run.active_trigger_run.is_some() {
            "version".into()
        } else {
            "manual".into()
        },
        trigger_version: run
            .active_trigger_run
            .as_ref()
            .map(|t| format!("{} {}", t.software, t.version)),
        started_by: run.started_by.clone(),
        ignore_fresh: run.ignore_fresh,
        created_ms: run.created_at,
        duration_ms,
        scenes_total: report.data.scenes.len(),
        scenes_passed: report
            .data
            .scenes
            .iter()
            .filter(|s| s.status == "pass")
            .count(),
        scenes_failed: report
            .data
            .scenes
            .iter()
            .filter(|s| s.status == "fail")
            .count(),
        tasks_passed,
        tasks_failed,
        scene_status: report
            .data
            .scenes
            .iter()
            .map(|s| (s.name.clone(), s.status.clone()))
            .collect(),
    };
    Ok(PreparedArchive {
        run_id: run_id.to_string(),
        run_json: redacted_run_json(run),
        secrets: run_secrets(run),
        log_start: run.log_start.clone(),
        duration_ms,
        report,
        entry,
    })
}

/// The part of archiving that reads and writes files. Takes no lock.
pub(super) fn write_bundle(
    store: &EvidenceStore,
    prepared: PreparedArchive,
    logs: Option<&Path>,
) -> Result<(), String> {
    let PreparedArchive {
        run_id,
        report,
        run_json,
        secrets,
        log_start,
        duration_ms,
        mut entry,
    } = prepared;
    let traffic = store.read_traffic(&run_id);
    let stats = compute_stats(&traffic);
    for a in stats.agents.keys() {
        if !entry.agents.contains(a) {
            entry.agents.push(a.clone());
        }
    }
    entry.agents.sort();

    let report_md = format!("{}\n{}", report.report, traffic_markdown(&stats));
    let report_json = serde_json::to_vec_pretty(&serde_json::json!({
        "report": report.data,
        "traffic": stats,
    }))
    .map_err(|e| e.to_string())?;
    let mut files: Vec<(String, Vec<u8>)> = vec![
        ("run.json".to_string(), run_json),
        ("report.md".to_string(), report_md.into_bytes()),
        ("report.json".to_string(), report_json),
    ];
    if let Some(dir) = logs {
        files.extend(log_excerpts(dir, &entry.agents, &log_start, &secrets));
    }
    files.extend(upload_entries(&crate::paths::get().uploads_dir, &run_id));
    files.push((
        "junit.xml".to_string(),
        junit_xml(&report.data, duration_ms).into_bytes(),
    ));
    files.push((
        "report.html".to_string(),
        report_html(&report.data, &entry).into_bytes(),
    ));
    files.push((
        "summary.json".to_string(),
        serde_json::to_vec_pretty(&entry).unwrap_or_default(),
    ));
    store
        .archive(entry, &files, &stats)
        .map_err(|e| e.to_string())
}

/// Takes the finished runs that have no bundle and are not being written, and marks
/// them `archiving` so no other pass takes them too.
pub(super) fn claim_pending(db: &mut Database) -> Vec<PreparedArchive> {
    let pending: Vec<String> = db
        .runs
        .iter()
        .filter(|(_, r)| !r.archived && !r.archiving && is_terminal(&r.run_state))
        .map(|(id, _)| id.clone())
        .collect();
    let mut claimed = Vec::new();
    for run_id in pending {
        match prepare_archive(db, &run_id) {
            Ok(prepared) => {
                if let Some(run) = db.runs.get_mut(&run_id) {
                    run.archiving = true;
                }
                claimed.push(prepared);
            }
            Err(e) => log::error!("Cannot archive run {}: {} (will retry)", run_id, e),
        }
    }
    claimed
}

/// Records how each claimed run went: written ones are `archived`, failed ones go back
/// to the pool for the next pass. Returns how many were written.
fn settle(db: &mut Database, outcomes: Vec<(String, Result<(), String>)>) -> usize {
    let mut written = 0;
    for (run_id, outcome) in outcomes {
        let run = db.runs.get_mut(&run_id);
        match outcome {
            Ok(()) => {
                if let Some(run) = run {
                    run.archived = true;
                    run.archiving = false;
                }
                written += 1;
                log::info!("Archived run {}", run_id);
            }
            Err(e) => {
                if let Some(run) = run {
                    run.archiving = false;
                }
                log::error!("Cannot archive run {}: {} (will retry)", run_id, e);
            }
        }
    }
    written
}

/// Archives every finished run that has no bundle yet, writing the files with the
/// database lock released: it is taken to claim the runs and again to record the
/// outcome. Returns how many were written.
pub(super) fn archive_pending<W>(db: &Mutex<Database>, write: W) -> usize
where
    W: Fn(PreparedArchive) -> Result<(), String>,
{
    let claimed = claim_pending(&mut db.lock().unwrap_or_else(|p| p.into_inner()));
    let outcomes = claimed
        .into_iter()
        .map(|prepared| (prepared.run_id.clone(), write(prepared)))
        .collect();
    settle(&mut db.lock().unwrap_or_else(|p| p.into_inner()), outcomes)
}

/// Archives while the caller keeps the lock (a stopped run, where the caller holds it
/// anyway). The tick and shutdown use `archive_pending`.
pub(super) fn archive_finished_runs(db: &mut Database, store: &EvidenceStore) -> usize {
    archive_finished_runs_with_logs(db, store, None)
}

pub(super) fn archive_finished_runs_with_logs(
    db: &mut Database,
    store: &EvidenceStore,
    logs: Option<&Path>,
) -> usize {
    let outcomes = claim_pending(db)
        .into_iter()
        .map(|prepared| (prepared.run_id.clone(), write_bundle(store, prepared, logs)))
        .collect();
    settle(db, outcomes)
}

/// For shutdown: archive whatever finished since the last tick.
pub fn archive_all_finished(
    db: &Arc<Mutex<Database>>,
    store: &EvidenceStore,
    logs: Option<&Path>,
) -> usize {
    archive_pending(db, |prepared| write_bundle(store, prepared, logs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        repository::memory::{ActiveRun, MemoryRepository},
        services::{expectations::ObservedExchange, ServerServices},
    };
    use moxidize_core::{
        api::agent::{AgentCapabilities, AgentRole, Arch, ConnectAgent, Os},
        scenario::TestScenario,
    };
    use serde_json::json;

    const SCENARIO: &str = r#"
name: bundle
description: test
variables: {}
parameters:
  api_key: super-secret-api-key
actions:
  - name: ExpectHeartbeat
    action: HttpResponse
    parameters:
      script: 'status_code == 200'
      match_path: /api/config
      timeout: 30s
files: []
scene_preparation: {}
scenes:
  - name: observe
    phases:
      - ExpectHeartbeat
"#;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mox-archive-{}-{}-{}",
            tag,
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    struct Fx {
        db: Arc<Mutex<Database>>,
        service: ProductionService,
        store: Arc<EvidenceStore>,
        run_id: String,
    }

    fn finished_run(tag: &str) -> Fx {
        finished_run_of(tag, SCENARIO)
    }

    fn finished_run_of(tag: &str, yaml: &str) -> Fx {
        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(yaml).unwrap();
        db.lock()
            .unwrap()
            .scenarios
            .insert(scenario.name.clone(), scenario);
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let store = Arc::new(EvidenceStore::open(&temp_root(tag)).unwrap());
        let service = ProductionService::new_with_evidence(
            MemoryRepository::new(&db, &scenarios),
            Some(store.clone()),
        );
        let run_id = service
            .start_scenario_with_lab("bundle".into(), None)
            .unwrap();
        service.register_new_agent(ConnectAgent {
            id: "a1".into(),
            hostname: "host-a1".into(),
            os: Os::Linux,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        Fx {
            db,
            service,
            store,
            run_id,
        }
    }

    fn heartbeat(seq: u64) -> ObservedExchange {
        ObservedExchange {
            seq,
            ts_ms: now_milliseconds(),
            method: "POST".into(),
            path: "/api/config".into(),
            status: 200,
            response_json: Some(json!({})),
            ..Default::default()
        }
    }

    #[test]
    fn should_not_hold_the_db_lock_while_a_bundle_is_written() {
        let f = finished_run("lock-free");
        f.service.observe_exchange("a1", heartbeat(1));
        let lock_was_free = std::cell::Cell::new(None);
        let written = archive_pending(&f.db, |prepared| {
            lock_was_free.set(Some(f.db.try_lock().is_ok()));
            write_bundle(&f.store, prepared, None)
        });
        assert_eq!(written, 1);
        assert_eq!(
            lock_was_free.get(),
            Some(true),
            "the database lock was held while the bundle was written"
        );
        assert!(f.db.lock().unwrap().runs[&f.run_id].archived);
        assert!(f.store.is_archived(&f.run_id));
    }

    #[test]
    fn a_run_being_archived_is_not_claimed_twice() {
        let f = finished_run("claimed-once");
        f.service.observe_exchange("a1", heartbeat(1));
        let mut db = f.db.lock().unwrap();
        assert_eq!(claim_pending(&mut db).len(), 1);
        assert_eq!(
            claim_pending(&mut db).len(),
            0,
            "claimed again while archiving"
        );
    }

    #[test]
    fn a_failed_write_is_retried_on_the_next_pass() {
        let f = finished_run("retry");
        f.service.observe_exchange("a1", heartbeat(1));
        assert_eq!(archive_pending(&f.db, |_| Err("disk full".into())), 0);
        assert!(!f.db.lock().unwrap().runs[&f.run_id].archived);
        assert_eq!(
            archive_pending(&f.db, |prepared| write_bundle(&f.store, prepared, None)),
            1
        );
    }

    #[test]
    fn unfinished_runs_are_not_archived() {
        let f = finished_run("unfinished");
        let mut db = f.db.lock().unwrap();
        assert_eq!(archive_finished_runs(&mut db, &f.store), 0);
        assert!(!f.store.is_archived(&f.run_id));
    }

    #[test]
    fn a_finished_run_gets_a_bundle_with_report_traffic_and_expectation_evidence() {
        let f = finished_run("bundle");
        f.store
            .append_traffic(&f.run_id, "a1", br#"{"schema":"moxidize.capture/v1","capture_id":"c","seq":1,"ts_start":"","ts_end":"","duration_ms":4.0,"client":{"peer":"","forwarded_for":null,"user_agent":null,"http_version":""},"moxidize_agent":"a1","run_id":null,"client_id":null,"request":{"method":"POST","path":"/api/config","query":null,"headers":{},"content_type":null,"content_encoding":null,"size_wire":0,"size_decoded":0,"sha256":"","body_kind":"empty","body_json":null,"body_text":null,"truncated":false,"json_error":null},"upstream":null,"response":{"status":200,"headers":{},"content_type":null,"content_encoding":null,"size_wire":2,"size_decoded":2,"sha256":"","body_kind":"json","body_json":{},"body_text":null,"truncated":false,"json_error":null},"error":null,"rhai":[],"redactions":[]}"#)
            .unwrap();
        let resolved = f.service.observe_exchange("a1", heartbeat(1));
        assert_eq!(resolved.len(), 1);

        let mut db = f.db.lock().unwrap();
        assert_eq!(archive_finished_runs(&mut db, &f.store), 1);
        assert!(db.runs[&f.run_id].archived);
        assert_eq!(archive_finished_runs(&mut db, &f.store), 0, "only once");
        drop(db);

        let dir = f.store.run_dir(&f.run_id);
        let md = std::fs::read_to_string(dir.join("report.md")).unwrap();
        assert!(md.contains("## Traffic expectations"), "{md}");
        assert!(md.contains("#1"), "evidence seq missing:\n{md}");
        assert!(
            md.contains("POST /api/config"),
            "traffic table missing:\n{md}"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("report.json")).unwrap()).unwrap();
        assert_eq!(report["report"]["expectations"][0]["status"], "pass");
        assert_eq!(
            report["report"]["expectations"][0]["passing_seqs"],
            json!([1])
        );
        assert_eq!(report["traffic"]["total"], 1);

        let entry = &f.store.list()[0];
        assert_eq!(
            (
                entry.run_id.as_str(),
                entry.scenario.as_str(),
                entry.status.as_str()
            ),
            (f.run_id.as_str(), "bundle", "pass")
        );
        assert_eq!(entry.agents, vec!["a1"]);
        assert_eq!(entry.exchanges, 1);
    }

    #[test]
    fn secrets_in_scenario_parameters_never_reach_the_bundle() {
        let f = finished_run("secrets");
        f.service.observe_exchange("a1", heartbeat(1));
        let mut db = f.db.lock().unwrap();
        archive_finished_runs(&mut db, &f.store);
        drop(db);
        let run_json =
            std::fs::read_to_string(f.store.run_dir(&f.run_id).join("run.json")).unwrap();
        assert!(
            !run_json.contains("super-secret-api-key"),
            "api key leaked into run.json"
        );
        assert!(run_json.contains("<redacted sha256:"));
        let sums = std::fs::read_to_string(f.store.run_dir(&f.run_id).join("SHA256SUMS")).unwrap();
        assert!(sums.contains("run.json") && sums.contains("report.md"));
    }

    #[test]
    fn a_credential_expanded_into_an_expectation_stays_redacted_everywhere() {
        const WITH_VARIABLE: &str = r#"
name: bundle
description: test
variables:
  api_key: super-secret-api-key
parameters: {}
actions:
  - name: ExpectKey
    action: HttpResponse
    parameters:
      script: 'status_code == 200 && body.key == "${api_key}"'
      match_path: /api/config
      timeout: 30s
files: []
scene_preparation: {}
scenes:
  - name: observe
    phases:
      - ExpectKey
"#;
        let f = finished_run_of("expanded-secret", WITH_VARIABLE);
        f.service.observe_exchange("a1", heartbeat(1));
        {
            let mut db = f.db.lock().unwrap();
            // The value really was expanded into the task, so the check below is not vacuous.
            let task = db.runs[&f.run_id]
                .scenario
                .tasks
                .iter()
                .find(|t| t.action == moxidize_core::action::TestActionType::HttpResponse)
                .unwrap();
            assert!(format!("{:?}", task.parameters).contains("super-secret-api-key"));
            // The 30 s window starts when the phase opens, which under load can be well
            // after the run was created, so measure from now rather than from creation.
            let now = now_milliseconds();
            let traffic = crate::services::production::traffic::TrafficBuffer::default();
            let evaluate = crate::services::production::server_tasks::evaluate_open_expectations;
            evaluate(&mut db, &traffic, now);
            evaluate(&mut db, &traffic, now + 31_000);
            archive_finished_runs(&mut db, &f.store);
        }
        let dir = f.store.run_dir(&f.run_id);
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).to_string();
                assert!(
                    !text.contains("super-secret-api-key"),
                    "secret leaked into {}",
                    path.display()
                );
                checked += 1;
            }
        }
        assert!(checked >= 4, "bundle files were not written");
        let run_json = std::fs::read_to_string(dir.join("run.json")).unwrap();
        assert!(run_json.contains("<redacted sha256:"));
    }

    #[test]
    fn a_stopped_run_is_archived_before_it_leaves_memory() {
        let f = finished_run("stopped");
        f.service.stop_run(&f.run_id).unwrap();
        assert!(f.db.lock().unwrap().runs.is_empty());
        assert!(f.store.is_archived(&f.run_id));
        assert!(f.store.run_dir(&f.run_id).join("report.md").exists());
    }

    #[test]
    fn stopping_every_scenario_archives_each_unfinished_run() {
        let f = finished_run("stop-all");
        f.service.stop_testing_scenario().unwrap();
        assert!(f.db.lock().unwrap().runs.is_empty());
        assert!(f.store.is_archived(&f.run_id));
    }

    #[test]
    fn the_bundle_has_junit_and_a_summary_matching_the_index() {
        let f = finished_run("junit");
        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        {
            let mut db = f.db.lock().unwrap();
            let traffic = crate::services::production::traffic::TrafficBuffer::default();
            let evaluate = crate::services::production::server_tasks::evaluate_open_expectations;
            evaluate(&mut db, &traffic, created);
            evaluate(&mut db, &traffic, created + 31_000);
            archive_finished_runs(&mut db, &f.store);
        }
        let dir = f.store.run_dir(&f.run_id);
        let junit = std::fs::read_to_string(dir.join("junit.xml")).unwrap();
        assert!(junit.contains("<testsuite name=\"bundle\""), "{junit}");
        assert!(junit.contains("<failure"), "{junit}");
        let summary: RunIndexEntry =
            serde_json::from_slice(&std::fs::read(dir.join("summary.json")).unwrap()).unwrap();
        let indexed = &f.store.list()[0];
        assert_eq!(summary.run_id, indexed.run_id);
        assert_eq!(indexed.trigger, "manual");
        assert!(indexed.created_ms > 0);
        assert_eq!(
            indexed.scene_status.get("observe").map(String::as_str),
            Some("fail")
        );
        let report = std::fs::read_to_string(dir.join("report.html")).unwrap();
        assert!(report.contains("observe") && report.contains("../index.html"));
        let index = std::fs::read_to_string(dir.parent().unwrap().join("index.html")).unwrap();
        assert!(
            index.contains(&format!("{}/report.html", f.run_id)),
            "{index}"
        );
    }

    #[test]
    fn junit_escapes_markup_in_failure_messages() {
        let mut data = ReportData::default();
        data.scenario_name = "s".into();
        data.expectations
            .push(moxidize_core::api::ExpectationReport {
                action: "HttpResponse".into(),
                status: "fail".into(),
                message: "got <b> & \"x\"".into(),
                ..Default::default()
            });
        let xml = junit_xml(&data, 1500);
        assert!(xml.contains("got &lt;b&gt; &amp; &quot;x&quot;"), "{xml}");
        assert!(xml.contains("failures=\"1\""));
    }

    #[test]
    fn a_report_is_still_served_after_the_run_left_memory() {
        let f = finished_run("fallback");
        f.service.stop_run(&f.run_id).unwrap();
        assert!(f.db.lock().unwrap().runs.is_empty());
        let by_id = f.service.generate_report(Some(&f.run_id)).unwrap();
        assert_eq!(by_id.data.run_id, f.run_id);
        assert!(by_id.report.contains("bundle"));
        let latest = f.service.generate_report(None).unwrap();
        assert_eq!(latest.data.run_id, f.run_id);
        assert!(f.service.generate_report(Some("nope")).is_err());
    }

    #[test]
    fn a_bundle_carries_only_the_log_lines_written_during_the_run() {
        let logs = temp_root("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let log = logs.join("agent-a1.log");
        let other = logs.join("agent-zz.log");
        std::fs::write(&log, "before the run\n").unwrap();
        std::fs::write(&other, "someone else\n").unwrap();

        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
        db.lock()
            .unwrap()
            .scenarios
            .insert(scenario.name.clone(), scenario);
        let scenarios = Arc::new(std::sync::RwLock::new(Vec::<TestScenario>::new()));
        let store = Arc::new(EvidenceStore::open(&temp_root("logs-store")).unwrap());
        let service = ProductionService::new_with_evidence_and_logs(
            MemoryRepository::new(&db, &scenarios),
            Some(store.clone()),
            Some(logs.clone()),
        );
        let run_id = service
            .start_scenario_with_lab("bundle".into(), None)
            .unwrap();
        service.register_new_agent(ConnectAgent {
            id: "a1".into(),
            hostname: "host-a1".into(),
            os: Os::Linux,
            arch: Arch::X64,
            ip: "127.0.0.1".into(),
            os_version: String::new(),
            tags: vec![],
            role: AgentRole::RunExecutor,
            capabilities: AgentCapabilities::default(),
        });
        db.lock()
            .unwrap()
            .agent_runs
            .entry("a1".into())
            .or_default()
            .insert(run_id.clone());
        let mut appended = std::fs::read_to_string(&log).unwrap();
        appended
            .push_str("2026-10-19 09:00:00 | unnamed | INFO  | No task to execute. Waiting...\n");
        appended.push_str("during the run\n");
        appended.push_str("registered with API_KEY='super-secret-api-key'\n");
        std::fs::write(&log, appended).unwrap();
        std::fs::write(&other, "someone else\nmore from someone else\n").unwrap();

        service.stop_run(&run_id).unwrap();
        let bundle = store.run_dir(&run_id).join("logs");
        let text = std::fs::read_to_string(bundle.join("agent-a1.log")).unwrap();
        assert!(text.starts_with("during the run\n"), "{text}");
        assert!(text.contains("registered with API_KEY="), "{text}");
        assert!(
            !text.contains("super-secret-api-key"),
            "the key a product logs must not reach the bundle: {text}"
        );
        assert!(!bundle.join("agent-zz.log").exists());
    }

    #[test]
    fn uploads_of_the_run_are_listed_and_oversized_ones_are_skipped() {
        let root = temp_root("uploads");
        let run = root.join("run-9");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("result.json"), b"{}").unwrap();
        let big = std::fs::File::create(run.join("huge.bin")).unwrap();
        big.set_len(MAX_UPLOAD_IN_BUNDLE + 1).unwrap();
        std::fs::create_dir_all(root.join("run-other")).unwrap();
        std::fs::write(root.join("run-other/not-mine.txt"), b"x").unwrap();

        let entries = upload_entries(&root, "run-9");
        let names: Vec<&str> = entries.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"uploads/result.json"), "{names:?}");
        assert!(names.contains(&"uploads/SKIPPED.txt"), "{names:?}");
        assert!(!names
            .iter()
            .any(|n| n.contains("huge") && !n.contains("SKIPPED")));
        assert!(!names.iter().any(|n| n.contains("not-mine")));
        assert!(upload_entries(&root, "run-none").is_empty());
    }

    #[test]
    fn a_failed_run_is_archived_with_its_failure() {
        let f = finished_run("failed");
        let created = f.db.lock().unwrap().runs[&f.run_id].created_at;
        {
            let mut db = f.db.lock().unwrap();
            let traffic = crate::services::production::traffic::TrafficBuffer::default();
            let evaluate = crate::services::production::server_tasks::evaluate_open_expectations;
            // The window opens when the expectation is first seen; then let it run out.
            assert!(evaluate(&mut db, &traffic, created).is_empty());
            assert_eq!(evaluate(&mut db, &traffic, created + 31_000).len(), 1);
            assert_eq!(archive_finished_runs(&mut db, &f.store), 1);
        }
        let md = std::fs::read_to_string(f.store.run_dir(&f.run_id).join("report.md")).unwrap();
        assert!(md.contains("❌") && md.contains("timed out"), "{md}");
        assert_eq!(f.store.list()[0].status, "fail");
    }

    #[test]
    fn report_without_an_id_is_the_latest_run() {
        let mut db = Database::default();
        let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
        let calc = crate::domains::scenario::CalculatedScenario::from_scenario(&scenario, None);
        for (id, at) in [("old", 100), ("newest", 300), ("mid", 200)] {
            db.runs.insert(
                id.into(),
                ActiveRun {
                    run_id: id.into(),
                    scenario: calc.clone(),
                    created_at: at,
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            ProductionService::build_report(&db, None)
                .unwrap()
                .data
                .run_id,
            "newest"
        );
    }
}
