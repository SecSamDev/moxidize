use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub fn now_milliseconds() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

/// Generate a short, unique trace identifier.
///
/// Format: `{timestamp_ms_hex}{seq_hex}` — 24 hex chars.
/// Guaranteed unique within the process lifetime; collision probability across
/// restarts is negligible for operational logging purposes.
pub fn generate_trace_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    format!("{:016x}{:08x}", now_ms, seq as u32)
}

pub const MOXIDIZE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn version_numeric() -> u64 {
    let mut version_num: Vec<u64> = MOXIDIZE_VERSION
            .split('.')
            .map(|v| v.parse::<u64>().unwrap())
            .collect();
        let mut version: u64 = 0;
        let mut multiply = 1;
        if version_num.len() > 3 {
            for _ in 0..(version_num.len() - 3) {
                version_num.remove(0);
            }
        }
        version_num.reverse();
        for v_n in version_num {
            version += v_n * multiply;
            multiply *= 1000;
        }
        version
}