//! Per-run evidence bundles on disk.
//!
//! ```text
//! runs/index.jsonl  index.html         one line per archived run; HTML overview
//! runs/<run_id>/
//!   run.json                            the run, secrets replaced by fingerprints
//!   report.md  report.json  report.html results, expectations, traffic table
//!   junit.xml  summary.json             JUnit results; the run's index line
//!   traffic/<agent>.jsonl               every proxied exchange, written live
//!   traffic/stats.json                  per-endpoint counts, statuses, latency
//!   SHA256SUMS
//! ```
//! Traffic is appended while the run is live; everything else is written once, when
//! the run finishes. The bundle outlives the in-memory run, which is pruned minutes
//! after it ends.
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        mpsc::{sync_channel, Receiver, SyncSender},
        Mutex,
    },
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::domains::capture::CaptureRecord;

/// Keeps only characters that are safe in a file name, so a run or agent id can never
/// climb out of the evidence directory.
pub fn safe_component(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    match cleaned.as_str() {
        "" | "." | ".." => "_".to_string(),
        _ => cleaned,
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RunIndexEntry {
    pub run_id: String,
    pub scenario: String,
    /// "pass" | "fail" | "partial" | "incomplete"
    pub status: String,
    pub archived_ms: i64,
    pub agents: Vec<String>,
    pub exchanges: u64,
    #[serde(default)]
    pub lab: Option<String>,
    /// Profiles the run was started with (the scenario's defaults first).
    #[serde(default)]
    pub profiles: Vec<String>,
    /// Variable values the run got from profiles and `--var`, credential-like names masked:
    /// which version was tested.
    #[serde(default)]
    pub values: BTreeMap<String, String>,
    /// "manual", or "version" when a version trigger started the run.
    #[serde(default)]
    pub trigger: String,
    /// `software version` that fired the trigger.
    #[serde(default)]
    pub trigger_version: Option<String>,
    /// The user who started the run; `None` for trigger runs.
    #[serde(default)]
    pub started_by: Option<String>,
    #[serde(default)]
    pub created_ms: i64,
    /// `requires_fresh_machine` was ignored for this run.
    #[serde(default)]
    pub ignore_fresh: bool,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub scenes_total: usize,
    #[serde(default)]
    pub scenes_passed: usize,
    #[serde(default)]
    pub scenes_failed: usize,
    #[serde(default)]
    pub tasks_passed: usize,
    #[serde(default)]
    pub tasks_failed: usize,
    /// Scene name to "pass" | "fail" | "partial" | "incomplete", for `compare` and `flaky`.
    #[serde(default)]
    pub scene_status: BTreeMap<String, String>,
}

pub fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn status_class(status: &str) -> &'static str {
    match status {
        "pass" => "pass",
        "fail" => "fail",
        _ => "other",
    }
}

const HTML_STYLE: &str = "body{font:14px system-ui,sans-serif;margin:2rem;color:#222}\
table{border-collapse:collapse}td,th{border:1px solid #ccc;padding:4px 10px;text-align:left}\
.pass{color:#0a7d2c;font-weight:600}.fail{color:#b3261e;font-weight:600}.other{color:#8a6d00}";

/// `staging+release-1.3.0 (version=1.3.0)`: the profiles and the values a run used.
pub fn profiles_text(e: &RunIndexEntry) -> String {
    let values: Vec<String> = e.values.iter().map(|(k, v)| format!("{k}={v}")).collect();
    match (e.profiles.is_empty(), values.is_empty()) {
        (true, true) => String::new(),
        (_, true) => e.profiles.join("+"),
        (true, false) => format!("({})", values.join(", ")),
        (false, false) => format!("{} ({})", e.profiles.join("+"), values.join(", ")),
    }
}

/// `runs/index.html`: every archived run, newest first, linking each run's `report.html`.
pub fn render_index_html(entries: &[RunIndexEntry]) -> String {
    let mut rows = String::new();
    for e in entries {
        rows.push_str(&format!(
            "<tr><td><a href=\"{dir}/report.html\">{id}</a></td><td>{scenario}</td><td>{lab}</td><td>{profiles}</td>\
<td class=\"{cls}\">{status}</td><td>{trigger}</td><td>{scenes}/{total}</td><td>{tp}/{tf}</td><td>{dur:.1}s</td></tr>\n",
            dir = html_escape(&safe_component(&e.run_id)),
            id = html_escape(&e.run_id),
            scenario = html_escape(&e.scenario),
            lab = html_escape(e.lab.as_deref().unwrap_or("")),
            profiles = html_escape(&profiles_text(e)),
            cls = status_class(&e.status),
            status = html_escape(&e.status),
            trigger = html_escape(
                &e.trigger_version
                    .clone()
                    .unwrap_or_else(|| e.trigger.clone())
            ),
            scenes = e.scenes_passed,
            total = e.scenes_total,
            tp = e.tasks_passed,
            tf = e.tasks_failed,
            dur = e.duration_ms as f64 / 1000.0,
        ));
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Runs</title><style>{HTML_STYLE}</style></head><body>\
<h1>Archived runs</h1><table><tr><th>Run</th><th>Scenario</th><th>Lab</th><th>Profiles</th><th>Status</th><th>Trigger</th>\
<th>Scenes passed</th><th>Tasks pass/fail</th><th>Duration</th></tr>\n{rows}</table></body></html>\n"
    )
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct EndpointStats {
    pub count: u64,
    pub statuses: BTreeMap<String, u64>,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub request_bytes: u64,
    pub response_bytes: u64,
    pub errors: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TrafficStats {
    pub total: u64,
    pub agents: BTreeMap<String, u64>,
    /// `"METHOD /path"` to its stats.
    pub by_endpoint: BTreeMap<String, EndpointStats>,
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((sorted.len() as f64) * p).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// Aggregates the records of a run's traffic files. Unparseable lines are skipped.
pub fn compute_stats(files: &[(String, Vec<u8>)]) -> TrafficStats {
    let mut stats = TrafficStats::default();
    let mut latencies: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (agent, content) in files {
        for line in String::from_utf8_lossy(content).lines() {
            let Ok(rec) = serde_json::from_str::<CaptureRecord>(line) else {
                continue;
            };
            stats.total += 1;
            *stats.agents.entry(agent.clone()).or_default() += 1;
            let key = format!("{} {}", rec.request.method, rec.request.path);
            let e = stats.by_endpoint.entry(key.clone()).or_default();
            e.count += 1;
            e.request_bytes += rec.request.message.size_wire as u64;
            if let Some(r) = &rec.response {
                *e.statuses.entry(r.status.to_string()).or_default() += 1;
                e.response_bytes += r.message.size_wire as u64;
            }
            if rec.error.is_some() {
                e.errors += 1;
            }
            latencies.entry(key).or_default().push(rec.duration_ms);
        }
    }
    for (key, mut l) in latencies {
        l.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if let Some(e) = stats.by_endpoint.get_mut(&key) {
            e.p50_ms = percentile(&l, 0.50);
            e.p95_ms = percentile(&l, 0.95);
            e.max_ms = l.last().copied().unwrap_or(0.0);
        }
    }
    stats
}

/// The traffic table of a report.
pub fn traffic_markdown(stats: &TrafficStats) -> String {
    let mut out = String::from("## Traffic\n\n");
    if stats.total == 0 {
        out.push_str("No proxied traffic was recorded for this run.\n");
        return out;
    }
    out.push_str(&format!(
        "{} exchange(s) from {} agent(s).\n\n",
        stats.total,
        stats.agents.len()
    ));
    out.push_str(
        "|Endpoint|Count|Statuses|p50 ms|p95 ms|max ms|Errors|\n|---|---|---|---|---|---|---|\n",
    );
    for (endpoint, e) in &stats.by_endpoint {
        let statuses: Vec<String> = e.statuses.iter().map(|(s, n)| format!("{s}×{n}")).collect();
        out.push_str(&format!(
            "|{}|{}|{}|{:.1}|{:.1}|{:.1}|{}|\n",
            endpoint,
            e.count,
            statuses.join(" "),
            e.p50_ms,
            e.p95_ms,
            e.max_ms,
            e.errors
        ));
    }
    out
}

/// How many capture lines may wait for the writer before callers wait for it.
const TRAFFIC_QUEUE: usize = 4096;

enum TrafficMsg {
    Line {
        run: String,
        agent: String,
        bytes: Vec<u8>,
    },
    /// Release the run's open files.
    Close(String),
    /// Answered once everything queued before it is on disk.
    Barrier(SyncSender<()>),
}

pub struct EvidenceStore {
    root: PathBuf,
    /// Capture lines go to a writer thread: the proxy handlers run on async workers
    /// and must not wait for the disk.
    traffic: SyncSender<TrafficMsg>,
    /// Held while `index.jsonl` (and the HTML built from it) is appended to or rewritten,
    /// so an archive and a prune cannot overwrite each other's change.
    index: Mutex<()>,
}

/// Owns the per-run traffic files; ends when the store (the only sender) is dropped,
/// after writing what is still queued.
fn write_traffic(root: PathBuf, queue: Receiver<TrafficMsg>) {
    let mut files: HashMap<(String, String), File> = HashMap::new();
    for msg in queue {
        match msg {
            TrafficMsg::Line { run, agent, bytes } => {
                if let Err(e) = append_line(&root, &mut files, run.clone(), agent, &bytes) {
                    log::error!("cannot write traffic for run {run}: {e}");
                }
            }
            TrafficMsg::Close(run) => files.retain(|(r, _), _| r != &run),
            TrafficMsg::Barrier(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn append_line(
    root: &Path,
    files: &mut HashMap<(String, String), File>,
    run: String,
    agent: String,
    line: &[u8],
) -> io::Result<()> {
    let key = (run, agent);
    if !files.contains_key(&key) {
        let dir = root.join(&key.0).join("traffic");
        fs::create_dir_all(&dir)?;
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("{}.jsonl", key.1)))?;
        files.insert(key.clone(), f);
    }
    let f = files.get_mut(&key).expect("just inserted");
    let mut buf = Vec::with_capacity(line.len() + 1);
    buf.extend_from_slice(line);
    buf.push(b'\n');
    // Flushed per line, so a crash loses at most the line being written.
    f.write_all(&buf)?;
    f.flush()
}

impl EvidenceStore {
    pub fn open(root: &Path) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let (traffic, queue) = sync_channel(TRAFFIC_QUEUE);
        let writer_root = root.to_path_buf();
        std::thread::Builder::new()
            .name("evidence-traffic".into())
            .spawn(move || write_traffic(writer_root, queue))?;
        Ok(Self {
            root: root.to_path_buf(),
            traffic,
            index: Mutex::new(()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.root.join(safe_component(run_id))
    }

    /// Queues one capture line for the run's file for `agent` and returns without
    /// waiting for the disk (a failed write is logged by the writer). It waits only when
    /// the writer is `TRAFFIC_QUEUE` lines behind.
    pub fn append_traffic(&self, run_id: &str, agent: &str, line: &[u8]) -> io::Result<()> {
        self.send(TrafficMsg::Line {
            run: safe_component(run_id),
            agent: safe_component(agent),
            bytes: line.to_vec(),
        })
    }

    fn send(&self, msg: TrafficMsg) -> io::Result<()> {
        self.traffic
            .send(msg)
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "the traffic writer stopped"))
    }

    /// Blocks until every line queued so far is on disk.
    pub fn flush_traffic(&self) {
        let (done, wait) = sync_channel(0);
        if self.send(TrafficMsg::Barrier(done)).is_ok() {
            let _ = wait.recv();
        }
    }

    /// Releases the run's open traffic files. Called when the run is archived.
    pub fn close_run(&self, run_id: &str) {
        let _ = self.send(TrafficMsg::Close(safe_component(run_id)));
    }

    /// The run's traffic files as `(agent, content)`.
    pub fn read_traffic(&self, run_id: &str) -> Vec<(String, Vec<u8>)> {
        self.flush_traffic();
        let dir = self.run_dir(run_id).join("traffic");
        let Ok(rd) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out: Vec<(String, Vec<u8>)> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let agent = name.strip_suffix(".jsonl")?.to_string();
                Some((agent, fs::read(e.path()).ok()?))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// A file of an archived run's bundle, or `None` if the run or file is missing.
    pub fn read_bundle_file(&self, run_id: &str, rel: &str) -> Option<Vec<u8>> {
        if !self.is_archived(run_id) {
            return None;
        }
        fs::read(self.run_dir(run_id).join(rel)).ok()
    }

    pub fn is_archived(&self, run_id: &str) -> bool {
        self.run_dir(run_id).join("SHA256SUMS").is_file()
    }

    /// Writes the run's bundle and indexes it. `files` are `(relative path, content)`;
    /// `traffic/stats.json` and `SHA256SUMS` are added here.
    pub fn archive(
        &self,
        mut entry: RunIndexEntry,
        files: &[(String, Vec<u8>)],
        stats: &TrafficStats,
    ) -> io::Result<()> {
        let dir = self.run_dir(&entry.run_id);
        fs::create_dir_all(dir.join("traffic"))?;
        // Lines queued before the run ended must be in the bundle and its checksums.
        self.close_run(&entry.run_id);
        self.flush_traffic();
        let mut all: Vec<(String, Vec<u8>)> = files.to_vec();
        all.push((
            "traffic/stats.json".into(),
            serde_json::to_vec_pretty(stats).unwrap_or_default(),
        ));
        for (rel, content) in &all {
            let path = dir.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, content)?;
        }
        // Checksums cover every file in the bundle, traffic included.
        let mut sums = String::new();
        let mut rels = Vec::new();
        collect_files(&dir, &dir, &mut rels)?;
        rels.sort();
        for rel in rels {
            if rel == "SHA256SUMS" {
                continue;
            }
            let data = fs::read(dir.join(&rel))?;
            sums.push_str(&format!("{:x}  {}\n", Sha256::digest(&data), rel));
        }
        fs::write(dir.join("SHA256SUMS"), sums)?;

        entry.exchanges = stats.total;
        let _index_guard = self.index.lock().unwrap_or_else(|p| p.into_inner());
        let mut index = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("index.jsonl"))?;
        let mut line = serde_json::to_vec(&entry).unwrap_or_default();
        line.push(b'\n');
        index.write_all(&line)?;
        index.flush()?;
        // The HTML index is a convenience: never fail the archive over it.
        if let Err(e) = fs::write(
            self.root.join("index.html"),
            render_index_html(&self.list()),
        ) {
            log::warn!("cannot write runs/index.html: {e}");
        }
        Ok(())
    }

    /// Archived runs, newest first.
    pub fn list(&self) -> Vec<RunIndexEntry> {
        let Ok(text) = fs::read_to_string(self.root.join("index.jsonl")) else {
            return Vec::new();
        };
        let mut entries: Vec<RunIndexEntry> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        entries.reverse();
        entries
    }

    /// The bundle as a gzipped tar with `<run_id>/` as its top directory.
    pub fn export_tar_gz(&self, run_id: &str) -> io::Result<Vec<u8>> {
        let dir = self.run_dir(run_id);
        if !dir.join("SHA256SUMS").is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "run is not archived",
            ));
        }
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut tar = tar::Builder::new(gz);
        tar.append_dir_all(safe_component(run_id), &dir)?;
        tar.into_inner()?.finish()
    }

    /// Deletes bundles archived more than `days` ago and drops them from the index.
    pub fn prune_older_than(&self, days: u64, now_ms: i64) -> usize {
        let retention_ms = i64::try_from(days)
            .unwrap_or(i64::MAX)
            .saturating_mul(86_400_000);
        let cutoff = now_ms.saturating_sub(retention_ms);
        let _index_guard = self.index.lock().unwrap_or_else(|p| p.into_inner());
        let all = self.list();
        let (keep, drop): (Vec<_>, Vec<_>) = all.into_iter().partition(|e| e.archived_ms >= cutoff);
        for e in &drop {
            let _ = fs::remove_dir_all(self.run_dir(&e.run_id));
        }
        if !drop.is_empty() {
            let mut text = String::new();
            for e in keep.iter().rev() {
                text.push_str(&serde_json::to_string(e).unwrap_or_default());
                text.push('\n');
            }
            let _ = fs::write(self.root.join("index.jsonl"), text);
            let _ = fs::write(self.root.join("index.html"), render_index_html(&keep));
        }
        drop.len()
    }
}

fn collect_files(base: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let path = e.path();
        if path.is_dir() {
            collect_files(base, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(base) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::capture::{CaptureRequest, CaptureResponse, CAPTURE_SCHEMA};
    use std::{io::Read, sync::Arc, time::Duration};

    fn temp_root(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mox-evidence-{}-{}-{}",
            tag,
            std::process::id(),
            crate::utils::generate_trace_id()
        ));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn record(seq: u64, method: &str, path: &str, status: u16, ms: f64) -> CaptureRecord {
        CaptureRecord {
            schema: CAPTURE_SCHEMA.into(),
            capture_id: "c".into(),
            seq,
            ts_start: String::new(),
            ts_end: String::new(),
            duration_ms: ms,
            client: Default::default(),
            moxidize_agent: None,
            run_id: None,
            client_id: None,
            request: CaptureRequest {
                method: method.into(),
                path: path.into(),
                ..Default::default()
            },
            upstream: None,
            response: Some(CaptureResponse {
                status,
                ..Default::default()
            }),
            error: None,
            rhai: vec![],
            mock: None,
            patched: None,
            attribution: None,
            redactions: vec![],
        }
    }

    fn line(r: &CaptureRecord) -> Vec<u8> {
        serde_json::to_vec(r).unwrap()
    }

    #[test]
    fn safe_component_cannot_escape_the_directory() {
        assert_eq!(safe_component("run-1_a.b"), "run-1_a.b");
        assert_eq!(safe_component("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(safe_component(".."), "_");
        assert_eq!(safe_component(""), "_");
        assert_eq!(safe_component("a/b\\c"), "a_b_c");
        assert!(!safe_component("../x").contains('/'));
    }

    #[test]
    fn traffic_is_written_per_run_and_agent_one_line_each() {
        let root = temp_root("traffic");
        let store = EvidenceStore::open(&root).unwrap();
        store
            .append_traffic("run-1", "agentA", &line(&record(1, "POST", "/a", 200, 1.0)))
            .unwrap();
        store
            .append_traffic("run-1", "agentA", &line(&record(2, "POST", "/a", 200, 1.0)))
            .unwrap();
        store
            .append_traffic("run-1", "agentB", &line(&record(3, "GET", "/b", 200, 1.0)))
            .unwrap();
        store
            .append_traffic("run-2", "agentA", &line(&record(4, "GET", "/c", 200, 1.0)))
            .unwrap();

        let files = store.read_traffic("run-1");
        assert_eq!(
            files.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
            vec!["agentA", "agentB"]
        );
        assert_eq!(String::from_utf8_lossy(&files[0].1).lines().count(), 2);
        assert_eq!(store.read_traffic("run-2").len(), 1);
        assert!(store.read_traffic("nope").is_empty());
    }

    #[test]
    fn hostile_ids_stay_inside_the_root() {
        let root = temp_root("hostile");
        let store = EvidenceStore::open(&root).unwrap();
        store
            .append_traffic("../../escape", "../agent", b"{}")
            .unwrap();
        assert!(!root.parent().unwrap().join("escape").exists());
        assert!(store.run_dir("../../escape").starts_with(&root));
    }

    #[test]
    fn stats_count_endpoints_statuses_percentiles_and_errors() {
        let mut bad = record(3, "POST", "/api/config", 502, 100.0);
        bad.error = Some(crate::domains::capture::CaptureError {
            kind: "upstream_connect".into(),
            message: "x".into(),
        });
        let content: Vec<u8> = [
            record(1, "POST", "/api/config", 200, 10.0),
            record(2, "POST", "/api/config", 200, 20.0),
            bad,
            record(4, "GET", "/api/online", 200, 5.0),
        ]
        .iter()
        .flat_map(|r| {
            let mut l = line(r);
            l.push(b'\n');
            l
        })
        .collect();
        let mut with_junk = content.clone();
        with_junk.extend_from_slice(b"not json\n");
        let stats = compute_stats(&[
            ("a1".into(), with_junk),
            (
                "a2".into(),
                line(&record(9, "GET", "/api/online", 200, 7.0)),
            ),
        ]);

        assert_eq!(stats.total, 5, "unparseable lines are skipped");
        assert_eq!(stats.agents["a1"], 4);
        let cfg = &stats.by_endpoint["POST /api/config"];
        assert_eq!(cfg.count, 3);
        assert_eq!((cfg.statuses["200"], cfg.statuses["502"]), (2, 1));
        assert_eq!(cfg.errors, 1);
        assert_eq!((cfg.p50_ms, cfg.max_ms), (20.0, 100.0));
        assert_eq!(stats.by_endpoint["GET /api/online"].count, 2);
    }

    #[test]
    fn traffic_table_lists_endpoints_and_handles_no_traffic() {
        assert!(traffic_markdown(&TrafficStats::default()).contains("No proxied traffic"));
        let content = line(&record(1, "POST", "/api/config", 200, 12.0));
        let md = traffic_markdown(&compute_stats(&[("a".into(), content)]));
        assert!(md.contains("|POST /api/config|1|200×1|"), "{md}");
    }

    #[test]
    fn archive_writes_files_checksums_and_an_index_entry() {
        let root = temp_root("archive");
        let store = EvidenceStore::open(&root).unwrap();
        store
            .append_traffic("run-1", "a1", &line(&record(1, "GET", "/x", 200, 1.0)))
            .unwrap();
        let stats = compute_stats(&store.read_traffic("run-1"));
        let entry = RunIndexEntry {
            run_id: "run-1".into(),
            scenario: "s".into(),
            status: "pass".into(),
            archived_ms: 1_000,
            agents: vec!["a1".into()],
            exchanges: 0,
            ..Default::default()
        };
        assert!(!store.is_archived("run-1"));
        store
            .archive(
                entry,
                &[
                    ("report.md".into(), b"# r".to_vec()),
                    ("run.json".into(), b"{}".to_vec()),
                ],
                &stats,
            )
            .unwrap();

        assert!(store.is_archived("run-1"));
        let dir = store.run_dir("run-1");
        assert_eq!(fs::read(dir.join("report.md")).unwrap(), b"# r");
        let sums = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
        for f in [
            "report.md",
            "run.json",
            "traffic/stats.json",
            "traffic/a1.jsonl",
        ] {
            assert!(
                sums.contains(&format!("  {f}\n")),
                "{f} missing from:\n{sums}"
            );
        }
        assert!(!sums.contains("SHA256SUMS"));
        let expected = format!("{:x}", Sha256::digest(b"# r"));
        assert!(sums.contains(&format!("{expected}  report.md")));

        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(
            (listed[0].run_id.as_str(), listed[0].exchanges),
            ("run-1", 1)
        );
    }

    #[test]
    fn list_is_newest_first_and_survives_a_reopen() {
        let root = temp_root("list");
        let store = EvidenceStore::open(&root).unwrap();
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            let e = RunIndexEntry {
                run_id: id.to_string(),
                archived_ms: i as i64,
                ..Default::default()
            };
            store.archive(e, &[], &TrafficStats::default()).unwrap();
        }
        let reopened = EvidenceStore::open(&root).unwrap();
        let ids: Vec<String> = reopened.list().into_iter().map(|e| e.run_id).collect();
        assert_eq!(ids, vec!["c", "b", "a"]);
    }

    #[test]
    fn export_is_a_gzipped_tar_with_the_run_as_top_directory() {
        let root = temp_root("export");
        let store = EvidenceStore::open(&root).unwrap();
        store
            .append_traffic("run-1", "a1", &line(&record(1, "GET", "/x", 200, 1.0)))
            .unwrap();
        let stats = compute_stats(&store.read_traffic("run-1"));
        let e = RunIndexEntry {
            run_id: "run-1".into(),
            ..Default::default()
        };
        store
            .archive(e, &[("report.md".into(), b"# r".to_vec())], &stats)
            .unwrap();

        let bytes = store.export_tar_gz("run-1").unwrap();
        let mut names = Vec::new();
        let mut ar = tar::Archive::new(flate2::read::GzDecoder::new(bytes.as_slice()));
        for entry in ar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let mut s = String::new();
            let _ = entry.read_to_string(&mut s);
            names.push(entry.path().unwrap().to_string_lossy().into_owned());
        }
        for f in [
            "run-1/report.md",
            "run-1/SHA256SUMS",
            "run-1/traffic/a1.jsonl",
            "run-1/traffic/stats.json",
        ] {
            assert!(names.iter().any(|n| n == f), "{f} not in {names:?}");
        }
        assert!(names.iter().all(|n| n.starts_with("run-1")), "{names:?}");
    }

    #[test]
    fn export_of_an_unarchived_run_is_not_found() {
        let store = EvidenceStore::open(&temp_root("missing")).unwrap();
        assert_eq!(
            store.export_tar_gz("nope").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    fn archive_entry(store: &EvidenceStore, id: &str, at: i64) {
        let e = RunIndexEntry {
            run_id: id.into(),
            archived_ms: at,
            ..Default::default()
        };
        store
            .archive(
                e,
                &[("report.md".into(), b"x".to_vec())],
                &TrafficStats::default(),
            )
            .unwrap();
    }

    #[test]
    fn should_not_prune_while_an_archive_is_updating_the_index() {
        let store = Arc::new(EvidenceStore::open(&temp_root("index-lock")).unwrap());
        archive_entry(&store, "old", 1_000);
        let held = store.index.lock().unwrap();
        let pruner = {
            let store = store.clone();
            std::thread::spawn(move || store.prune_older_than(1, 10 * 86_400_000))
        };
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !pruner.is_finished(),
            "prune rewrote the index while another writer held it"
        );
        drop(held);
        assert_eq!(pruner.join().unwrap(), 1);
    }

    #[test]
    fn should_not_archive_while_a_prune_is_rewriting_the_index() {
        let store = Arc::new(EvidenceStore::open(&temp_root("index-lock-archive")).unwrap());
        let held = store.index.lock().unwrap();
        let archiver = {
            let store = store.clone();
            std::thread::spawn(move || archive_entry(&store, "new", 5_000))
        };
        std::thread::sleep(Duration::from_millis(150));
        assert!(
            !archiver.is_finished(),
            "archive appended to the index while another writer held it"
        );
        drop(held);
        archiver.join().unwrap();
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn a_retention_too_long_to_count_prunes_nothing() {
        let store = EvidenceStore::open(&temp_root("retention-overflow")).unwrap();
        archive_entry(&store, "kept", 1_000);
        for days in [u64::MAX, u64::MAX / 2, i64::MAX as u64] {
            assert_eq!(store.prune_older_than(days, 5_000_000_000), 0, "{days}");
        }
        assert!(store.is_archived("kept"));
    }

    #[test]
    fn traffic_appended_from_several_threads_stays_whole_and_ordered_per_thread() {
        let store = Arc::new(EvidenceStore::open(&temp_root("traffic-threads")).unwrap());
        let writers: Vec<_> = (0..4)
            .map(|t| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for n in 0..50 {
                        let line = format!("{{\"thread\":{t},\"n\":{n}}}");
                        store.append_traffic("run", "a1", line.as_bytes()).unwrap();
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let traffic = store.read_traffic("run");
        assert_eq!(traffic.len(), 1);
        let text = String::from_utf8(traffic[0].1.clone()).unwrap();
        let lines: Vec<serde_json::Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).expect("a torn line"))
            .collect();
        assert_eq!(lines.len(), 200);
        for t in 0..4 {
            let seen: Vec<i64> = lines
                .iter()
                .filter(|l| l["thread"] == t)
                .map(|l| l["n"].as_i64().unwrap())
                .collect();
            assert_eq!(seen, (0..50).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_traffic_file_that_cannot_be_written_does_not_fail_the_caller_or_stop_the_writer() {
        let root = temp_root("traffic-unwritable");
        let store = EvidenceStore::open(&root).unwrap();
        // A file where the run's directory must go.
        fs::write(root.join("blocked"), b"not a directory").unwrap();
        store.append_traffic("blocked", "a1", b"{}").unwrap();
        store
            .append_traffic("fine", "a1", b"{\"ok\":true}")
            .unwrap();
        let traffic = store.read_traffic("fine");
        assert_eq!(traffic.len(), 1);
        assert_eq!(traffic[0].1, b"{\"ok\":true}\n");
    }

    #[test]
    fn archiving_a_run_includes_traffic_appended_just_before() {
        let store = EvidenceStore::open(&temp_root("traffic-before-archive")).unwrap();
        store.append_traffic("run-9", "a1", b"{\"n\":1}").unwrap();
        store.append_traffic("run-9", "a1", b"{\"n\":2}").unwrap();
        archive_entry(&store, "run-9", 1);
        let file = fs::read_to_string(store.run_dir("run-9").join("traffic/a1.jsonl")).unwrap();
        assert_eq!(file.lines().count(), 2);
        let sums = fs::read_to_string(store.run_dir("run-9").join("SHA256SUMS")).unwrap();
        assert!(sums.contains("traffic/a1.jsonl"));
    }

    #[test]
    fn prune_removes_old_bundles_and_keeps_new_ones() {
        let root = temp_root("prune");
        let store = EvidenceStore::open(&root).unwrap();
        let day = 86_400_000;
        for (id, at) in [("old", 1_000), ("new", 100 * day)] {
            let e = RunIndexEntry {
                run_id: id.into(),
                archived_ms: at,
                ..Default::default()
            };
            store
                .archive(
                    e,
                    &[("report.md".into(), b"x".to_vec())],
                    &TrafficStats::default(),
                )
                .unwrap();
        }
        let removed = store.prune_older_than(90, 100 * day + 1);
        assert_eq!(removed, 1);
        assert!(!store.is_archived("old") && store.is_archived("new"));
        assert_eq!(
            store
                .list()
                .iter()
                .map(|e| e.run_id.as_str())
                .collect::<Vec<_>>(),
            vec!["new"]
        );
    }
}
