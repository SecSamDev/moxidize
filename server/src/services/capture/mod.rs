//! Recording of proxied exchanges. The proxy builds a [`CaptureRecord`] per
//! exchange and hands it to a [`CaptureSink`]; the JSONL sink appends one line per
//! record from a dedicated writer thread so the request path never blocks on disk.
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Mutex,
    },
    thread::JoinHandle,
};

use crate::domains::capture::{CaptureRecord, CaptureSummary, CAPTURE_SCHEMA};

pub mod body;
pub mod redact;

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub trait CaptureSink: Send + Sync {
    /// Sequence number for the next exchange, assigned when the request arrives so
    /// the order in the file follows arrival, not completion (long-polls finish late).
    fn next_seq(&self) -> u64;
    fn capture_id(&self) -> &str;
    fn record(&self, record: CaptureRecord);
    /// Flushes everything and writes the summary. Safe to call more than once.
    fn shutdown(&self);
}

#[derive(Default)]
struct Stats {
    total: u64,
    errors: u64,
    write_errors: u64,
    by_endpoint: BTreeMap<String, u64>,
    by_status: BTreeMap<String, u64>,
}

pub struct JsonlCaptureSink {
    capture_id: String,
    started: String,
    path: PathBuf,
    seq: AtomicU64,
    tx: Mutex<Option<mpsc::SyncSender<CaptureRecord>>>,
    /// Records refused because the writer could not keep up.
    dropped: AtomicU64,
    writer: Mutex<Option<JoinHandle<Stats>>>,
}

impl JsonlCaptureSink {
    /// Records dropped so far because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn summary_path(capture: &Path) -> PathBuf {
        let mut name = capture.file_name().unwrap_or_default().to_os_string();
        name.push(".summary.json");
        capture.with_file_name(name)
    }

    /// Records waiting for the writer before new ones are dropped.
    const QUEUE_CAPACITY: usize = 4096;

    pub fn open(path: &Path) -> std::io::Result<Self> {
        Self::open_with_capacity(path, Self::QUEUE_CAPACITY)
    }

    pub fn open_with_capacity(path: &Path, capacity: usize) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        let (tx, rx) = mpsc::sync_channel::<CaptureRecord>(capacity);
        let writer = std::thread::Builder::new()
            .name("capture-writer".into())
            .spawn(move || {
                let mut stats = Stats::default();
                while let Ok(rec) = rx.recv() {
                    stats.total += 1;
                    if rec.error.is_some() {
                        stats.errors += 1;
                    }
                    let endpoint = format!("{} {}", rec.request.method, rec.request.path);
                    *stats.by_endpoint.entry(endpoint).or_default() += 1;
                    if let Some(r) = &rec.response {
                        *stats.by_status.entry(r.status.to_string()).or_default() += 1;
                    }
                    let mut line = match serde_json::to_vec(&rec) {
                        Ok(l) => l,
                        Err(e) => {
                            log::error!("capture: cannot serialize record {}: {}", rec.seq, e);
                            stats.write_errors += 1;
                            continue;
                        }
                    };
                    line.push(b'\n');
                    // One write per record, flushed, so a killed process loses at
                    // most the record in flight.
                    if let Err(e) = file.write_all(&line).and_then(|_| file.flush()) {
                        log::error!("capture: write failed: {}", e);
                        stats.write_errors += 1;
                    }
                }
                stats
            })?;
        Ok(Self {
            capture_id: uuid_like(),
            started: now_rfc3339(),
            path: path.to_path_buf(),
            seq: AtomicU64::new(1),
            tx: Mutex::new(Some(tx)),
            dropped: AtomicU64::new(0),
            writer: Mutex::new(Some(writer)),
        })
    }
}

/// Unique enough to tell two proxy runs apart without pulling in a UUID crate.
fn uuid_like() -> String {
    use rand::RngCore;
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl CaptureSink for JsonlCaptureSink {
    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    fn capture_id(&self) -> &str {
        &self.capture_id
    }

    fn record(&self, record: CaptureRecord) {
        let guard = self.tx.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(tx) => {
                // Never wait for the disk: a slow one must not stall proxied requests.
                match tx.try_send(record) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => {
                        if self.dropped.fetch_add(1, Ordering::Relaxed) == 0 {
                            log::error!("capture: writer cannot keep up, dropping records");
                        }
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        log::error!("capture: writer is gone, record dropped")
                    }
                }
            }
            None => log::warn!("capture: record after shutdown dropped"),
        }
    }

    fn shutdown(&self) {
        self.tx.lock().unwrap_or_else(|p| p.into_inner()).take();
        let handle = self.writer.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(handle) = handle else { return };
        let stats = handle.join().unwrap_or_default();
        let summary = CaptureSummary {
            schema: CAPTURE_SCHEMA.to_string(),
            capture_id: self.capture_id.clone(),
            started: self.started.clone(),
            ended: now_rfc3339(),
            total: stats.total,
            errors: stats.errors,
            write_errors: stats.write_errors,
            dropped: self.dropped(),
            by_endpoint: stats.by_endpoint,
            by_status: stats.by_status,
        };
        match serde_json::to_vec_pretty(&summary) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(Self::summary_path(&self.path), bytes) {
                    log::error!("capture: cannot write summary: {}", e);
                }
            }
            Err(e) => log::error!("capture: cannot serialize summary: {}", e),
        }
    }
}

/// In-memory sink for tests.
#[derive(Default)]
pub struct MemoryCaptureSink {
    seq: AtomicU64,
    records: Mutex<Vec<CaptureRecord>>,
}

impl MemoryCaptureSink {
    pub fn new() -> Self {
        Self {
            seq: AtomicU64::new(1),
            records: Mutex::new(Vec::new()),
        }
    }

    pub fn records(&self) -> Vec<CaptureRecord> {
        self.records.lock().unwrap().clone()
    }
}

impl CaptureSink for MemoryCaptureSink {
    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }
    fn capture_id(&self) -> &str {
        "memory"
    }
    fn record(&self, record: CaptureRecord) {
        self.records.lock().unwrap().push(record);
    }
    fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domains::capture::{CaptureRequest, CaptureResponse};
    use std::sync::Arc;

    fn record(seq: u64, path: &str, status: u16, error: bool) -> CaptureRecord {
        CaptureRecord {
            schema: CAPTURE_SCHEMA.to_string(),
            capture_id: "t".into(),
            seq,
            ts_start: now_rfc3339(),
            ts_end: now_rfc3339(),
            duration_ms: 1.0,
            client: Default::default(),
            moxidize_agent: None,
            run_id: None,
            client_id: None,
            request: CaptureRequest {
                method: "POST".into(),
                path: path.into(),
                ..Default::default()
            },
            upstream: None,
            response: Some(CaptureResponse {
                status,
                ..Default::default()
            }),
            error: error.then(|| crate::domains::capture::CaptureError {
                kind: "upstream_connect".into(),
                message: "x".into(),
            }),
            rhai: vec![],
            mock: None,
            patched: None,
            attribution: None,
            redactions: vec![],
        }
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-capture-{}-{}", name, uuid_like()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("capture.jsonl")
    }

    #[test]
    fn records_are_written_one_per_line_and_summarised() {
        let path = temp_file("basic");
        let sink = JsonlCaptureSink::open(&path).unwrap();
        sink.record(record(sink.next_seq(), "/api/config", 200, false));
        sink.record(record(sink.next_seq(), "/api/config", 200, false));
        sink.record(record(sink.next_seq(), "/api/register", 502, true));
        sink.shutdown();

        let lines: Vec<_> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(lines.len(), 3);
        let seqs: Vec<u64> = lines
            .iter()
            .map(|l| serde_json::from_str::<CaptureRecord>(l).unwrap().seq)
            .collect();
        assert_eq!(seqs, vec![1, 2, 3]);

        let summary: CaptureSummary =
            serde_json::from_slice(&std::fs::read(JsonlCaptureSink::summary_path(&path)).unwrap())
                .unwrap();
        assert_eq!(summary.total, 3);
        assert_eq!(summary.errors, 1);
        assert_eq!(summary.by_endpoint["POST /api/config"], 2);
        assert_eq!(summary.by_status["200"], 2);
        assert_eq!(summary.by_status["502"], 1);
        assert_eq!(summary.capture_id, sink.capture_id());
    }

    #[test]
    fn shutdown_twice_is_harmless_and_late_records_are_dropped() {
        let path = temp_file("twice");
        let sink = JsonlCaptureSink::open(&path).unwrap();
        sink.record(record(1, "/a", 200, false));
        sink.shutdown();
        sink.shutdown();
        sink.record(record(2, "/b", 200, false));
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    }

    #[test]
    fn file_is_appended_not_truncated_across_opens() {
        let path = temp_file("append");
        for n in 0..2 {
            let sink = JsonlCaptureSink::open(&path).unwrap();
            sink.record(record(n, "/a", 200, false));
            sink.shutdown();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
    }

    #[test]
    fn concurrent_writers_produce_parseable_lines_with_unique_seq() {
        let path = temp_file("stress");
        let sink = Arc::new(JsonlCaptureSink::open(&path).unwrap());
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let sink = sink.clone();
                std::thread::spawn(move || {
                    for _ in 0..250 {
                        let seq = sink.next_seq();
                        sink.record(record(seq, "/api/telemetry", 200, false));
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        sink.shutdown();
        let content = std::fs::read_to_string(&path).unwrap();
        let mut seqs: Vec<u64> = content
            .lines()
            .map(|l| {
                serde_json::from_str::<CaptureRecord>(l)
                    .expect("every line parses")
                    .seq
            })
            .collect();
        assert_eq!(seqs.len(), 2000);
        seqs.sort_unstable();
        seqs.dedup();
        assert_eq!(seqs.len(), 2000, "seq numbers must be unique");
    }

    #[test]
    fn should_count_records_dropped_when_the_queue_is_full() {
        let path = temp_file("bounded");
        let sink = JsonlCaptureSink::open_with_capacity(&path, 1).unwrap();
        for _ in 0..2000 {
            let seq = sink.next_seq();
            sink.record(record(seq, "/api/telemetry", 200, false));
        }
        let dropped = sink.dropped();
        sink.shutdown();
        let written = std::fs::read_to_string(&path).unwrap().lines().count() as u64;
        assert_eq!(
            written + dropped,
            2000,
            "every record is written or counted"
        );
        let summary: CaptureSummary =
            serde_json::from_slice(&std::fs::read(JsonlCaptureSink::summary_path(&path)).unwrap())
                .unwrap();
        assert_eq!(summary.dropped, dropped);
    }

    #[test]
    fn open_fails_when_the_path_is_unusable() {
        let blocker =
            std::env::temp_dir().join(format!("mox-capture-blocker-{}", std::process::id()));
        std::fs::write(&blocker, "x").unwrap();
        let result = JsonlCaptureSink::open(&blocker.join("capture.jsonl"));
        std::fs::remove_file(&blocker).unwrap();
        assert!(result.is_err());
    }
}
