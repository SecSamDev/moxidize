//! `moxidize-cli run --wait`: poll a started run until it finishes.
//!
//! Exit codes: 0 the run passed, 1 it failed or was aborted, 2 `--timeout` elapsed.
//! A failed poll (server restarting, network blip) is retried until the timeout; it never
//! ends the wait by itself.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use moxidize_core::api::run::RunState;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const JUNIT_RETRIES: u32 = 15;
/// A run the server neither holds nor archived for this long is reported as lost.
const UNKNOWN_GRACE: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail,
    Aborted,
    Timeout,
    /// The server has no trace of the run (neither live nor archived).
    Lost,
}

impl Outcome {
    pub fn exit_code(self) -> i32 {
        match self {
            Outcome::Pass => 0,
            Outcome::Fail | Outcome::Aborted | Outcome::Lost => 1,
            Outcome::Timeout => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Fail => "fail",
            Outcome::Aborted => "aborted",
            Outcome::Timeout => "timeout",
            Outcome::Lost => "lost",
        }
    }
}

/// What one poll found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Running,
    Finished(Outcome),
    /// The server does not know the run (any more) and the archive has no entry yet.
    Unknown,
}

pub fn outcome_for_state(state: &RunState) -> Option<Outcome> {
    match state {
        RunState::Running => None,
        RunState::Completed => Some(Outcome::Pass),
        RunState::Failed => Some(Outcome::Fail),
        RunState::Aborted => Some(Outcome::Aborted),
    }
}

/// Archive status of a finished run ("pass" | "fail" | "partial" | "incomplete").
pub fn outcome_for_archive_status(status: &str) -> Outcome {
    match status {
        "pass" => Outcome::Pass,
        _ => Outcome::Fail,
    }
}

const TIMEOUT_FORMS: &str = "accepted forms: 90 (seconds), 90s, 500ms, 30m, 2h, 1h30m, 1h30m15s";

/// Strict duration for `--timeout`: a bare number of seconds, `ms`/`s`/`m`/`h` units, or
/// `h`+`m`(+`s`) combinations. Anything else is an error: the lenient parser used for
/// scenario files turns `30min` into one second, which would end a wait immediately.
pub fn parse_timeout(text: &str) -> Result<Duration, String> {
    let bad = || format!("--timeout '{text}' is not a valid duration ({TIMEOUT_FORMS})");
    let t = text.trim();
    if t.is_empty() || !t.is_ascii() {
        return Err(bad());
    }
    let number = |s: &str| -> Option<u64> {
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse().ok()
        } else {
            None
        }
    };
    let total = if let Some(n) = number(t) {
        Duration::from_secs(n)
    } else if let Some(n) = t.strip_suffix("ms").and_then(number) {
        Duration::from_millis(n)
    } else {
        // h, m, s parts in that order, each at most once.
        let mut rest = t;
        let mut secs: u64 = 0;
        let mut any = false;
        for (unit, mult) in [('h', 3600u64), ('m', 60), ('s', 1)] {
            if let Some(i) = rest.find(unit) {
                let n = number(&rest[..i]).ok_or_else(bad)?;
                secs = secs
                    .checked_add(n.checked_mul(mult).ok_or_else(bad)?)
                    .ok_or_else(bad)?;
                rest = &rest[i + 1..];
                any = true;
            }
        }
        if !any || !rest.is_empty() {
            return Err(bad());
        }
        Duration::from_secs(secs)
    };
    if total.is_zero() {
        return Err(format!("--timeout '{text}' must be greater than zero"));
    }
    Ok(total)
}

/// Calls `poll` every `interval` until it reports a final outcome or `deadline` passes.
/// Poll errors are reported through `on_error` and retried.
pub fn poll_until(
    deadline: Instant,
    interval: Duration,
    mut poll: impl FnMut() -> Result<Seen, String>,
    mut on_error: impl FnMut(&str),
) -> Outcome {
    poll_until_with_grace(deadline, interval, UNKNOWN_GRACE, &mut poll, &mut on_error)
}

pub fn poll_until_with_grace(
    deadline: Instant,
    interval: Duration,
    unknown_grace: Duration,
    mut poll: impl FnMut() -> Result<Seen, String>,
    mut on_error: impl FnMut(&str),
) -> Outcome {
    let mut unknown_since: Option<Instant> = None;
    loop {
        match poll() {
            Ok(Seen::Finished(o)) => return o,
            Ok(Seen::Unknown) => {
                let since = *unknown_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= unknown_grace {
                    return Outcome::Lost;
                }
            }
            Ok(Seen::Running) => unknown_since = None,
            Err(e) => on_error(&e),
        }
        let now = Instant::now();
        if now >= deadline {
            return Outcome::Timeout;
        }
        std::thread::sleep(interval.min(deadline - now));
    }
}

/// A minimal JUnit document for when the server's own `junit.xml` is not available.
pub fn fallback_junit(run_id: &str, outcome: Outcome) -> String {
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    let id = esc(run_id);
    let failure = match outcome {
        Outcome::Pass => String::new(),
        o => format!("<failure message=\"run {}\"/>", o.label()),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"{id}\" tests=\"1\" failures=\"{}\" errors=\"0\" skipped=\"0\"><testcase classname=\"moxidize\" name=\"{id}\">{failure}</testcase></testsuite>\n",
        if outcome == Outcome::Pass { 0 } else { 1 }
    )
}

fn junit_path(base: &Path, index: usize, total: usize) -> std::path::PathBuf {
    if total <= 1 {
        return base.to_path_buf();
    }
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "junit".into());
    let name = match base.extension() {
        Some(ext) => format!("{stem}.{}.{}", index + 1, ext.to_string_lossy()),
        None => format!("{stem}.{}", index + 1),
    };
    base.with_file_name(name)
}

/// Waits for every run in `run_ids` within `limit` and returns the process exit code.
pub fn wait_for_runs(run_ids: &[String], limit: Duration, junit: Option<&Path>, json: bool) -> i32 {
    let token = match crate::auth::load_session_token() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot wait for the run(s): {e}");
            return 1;
        }
    };
    let deadline = Instant::now() + limit;
    let mut worst = 0;
    for (i, id) in run_ids.iter().enumerate() {
        let mut last_error = String::new();
        let outcome = poll_until(
            deadline,
            POLL_INTERVAL,
            || poll_server(&token, id),
            |e| {
                if e != last_error {
                    eprintln!("warning: {e} (retrying)");
                    last_error = e.to_string();
                }
            },
        );
        if json {
            println!(
                "{}",
                serde_json::json!({"run_id": id, "outcome": outcome.label()})
            );
        } else {
            println!("Run {id}: {}", outcome.label());
        }
        if let Some(base) = junit {
            let path = junit_path(base, i, run_ids.len());
            let xml = fetch_junit(&token, id, outcome);
            if let Err(e) = std::fs::write(&path, xml) {
                eprintln!("cannot write {}: {e}", path.display());
                worst = worst.max(1);
            }
        }
        worst = worst_exit(worst, outcome.exit_code());
    }
    worst
}

/// Timeout (2) outranks failure (1) outranks pass (0).
pub fn worst_exit(a: i32, b: i32) -> i32 {
    a.max(b)
}

fn poll_server(token: &str, run_id: &str) -> Result<Seen, String> {
    use crate::transport::{get_run_summary, list_archive};
    match get_run_summary(token, run_id)? {
        Some(summary) => Ok(match outcome_for_state(&summary.state) {
            Some(o) => Seen::Finished(o),
            None => Seen::Running,
        }),
        None => {
            // Finished runs leave memory after a while; the archive remembers them.
            let archive = list_archive(token)?;
            let entry = archive
                .iter()
                .find(|e| e.get("run_id").and_then(|v| v.as_str()) == Some(run_id));
            Ok(match entry {
                Some(e) => Seen::Finished(outcome_for_archive_status(
                    e.get("status").and_then(|v| v.as_str()).unwrap_or(""),
                )),
                None => Seen::Unknown,
            })
        }
    }
}

fn fetch_junit(token: &str, run_id: &str, outcome: Outcome) -> String {
    // The bundle is written just after the run finishes: give it a moment.
    if !matches!(outcome, Outcome::Timeout | Outcome::Lost) {
        for _ in 0..JUNIT_RETRIES {
            match crate::transport::get_run_junit(token, run_id) {
                Ok(Some(xml)) => return xml,
                Ok(None) | Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }
    eprintln!("warning: the server's junit.xml is not available; writing a summary-only one");
    fallback_junit(run_id, outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_maps_to_outcome_and_exit_code() {
        assert_eq!(outcome_for_state(&RunState::Running), None);
        let code = |s| outcome_for_state(&s).unwrap().exit_code();
        assert_eq!(code(RunState::Completed), 0);
        assert_eq!(code(RunState::Failed), 1);
        assert_eq!(code(RunState::Aborted), 1);
        assert_eq!(Outcome::Timeout.exit_code(), 2);
        assert_eq!(outcome_for_archive_status("pass"), Outcome::Pass);
        assert_eq!(outcome_for_archive_status("partial"), Outcome::Fail);
    }

    #[test]
    fn timeout_parsing_is_strict() {
        let ok = |t: &str| parse_timeout(t).unwrap();
        assert_eq!(ok("90"), Duration::from_secs(90));
        assert_eq!(ok("90s"), Duration::from_secs(90));
        assert_eq!(ok("500ms"), Duration::from_millis(500));
        assert_eq!(ok("2m"), Duration::from_secs(120));
        assert_eq!(ok("2h"), Duration::from_secs(7200));
        assert_eq!(ok("1h30m"), Duration::from_secs(5400));
        assert_eq!(ok("1h30m15s"), Duration::from_secs(5415));
        for bad in [
            "30min", "45 min", "2 hours", "abc", "", "0", "0s", "1m1h", "h", "-5", "1.5h",
        ] {
            let e = parse_timeout(bad).unwrap_err();
            assert!(e.contains("--timeout"), "{bad}: {e}");
        }
        assert!(parse_timeout("30min")
            .unwrap_err()
            .contains("accepted forms"));
    }

    #[test]
    fn a_run_unknown_to_the_server_is_reported_lost_after_the_grace_period() {
        let start = Instant::now();
        let o = poll_until_with_grace(
            start + Duration::from_secs(30),
            Duration::from_millis(5),
            Duration::from_millis(40),
            || Ok(Seen::Unknown),
            |_| {},
        );
        assert_eq!(o, Outcome::Lost);
        assert_eq!(o.exit_code(), 1);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn polling_survives_transient_errors_until_the_run_finishes() {
        let mut calls = 0;
        let mut errors = 0;
        let o = poll_until(
            Instant::now() + Duration::from_secs(5),
            Duration::from_millis(1),
            || {
                calls += 1;
                match calls {
                    1 => Err("connection refused".to_string()),
                    2 => Ok(Seen::Running),
                    3 => Ok(Seen::Unknown),
                    4 => Err("503".to_string()),
                    _ => Ok(Seen::Finished(Outcome::Pass)),
                }
            },
            |_| errors += 1,
        );
        assert_eq!(o, Outcome::Pass);
        assert_eq!(calls, 5);
        assert_eq!(errors, 2);
    }

    #[test]
    fn polling_times_out_even_when_every_poll_fails() {
        let start = Instant::now();
        let o = poll_until(
            start + Duration::from_millis(60),
            Duration::from_millis(10),
            || Err("down".to_string()),
            |_| {},
        );
        assert_eq!(o, Outcome::Timeout);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn polling_gives_a_failed_run_exit_one() {
        let o = poll_until(
            Instant::now() + Duration::from_secs(1),
            Duration::from_millis(1),
            || Ok(Seen::Finished(Outcome::Fail)),
            |_| {},
        );
        assert_eq!(o.exit_code(), 1);
    }

    #[test]
    fn fallback_junit_reflects_the_outcome_and_escapes_the_id() {
        let pass = fallback_junit("r<1>", Outcome::Pass);
        assert!(pass.contains("failures=\"0\"") && pass.contains("r&lt;1&gt;"));
        let fail = fallback_junit("r1", Outcome::Timeout);
        assert!(fail.contains("failures=\"1\"") && fail.contains("timeout"));
    }

    #[test]
    fn several_runs_get_numbered_junit_files() {
        let base = Path::new("out/junit.xml");
        assert_eq!(junit_path(base, 0, 1), base);
        assert_eq!(junit_path(base, 1, 2), Path::new("out/junit.2.xml"));
        assert_eq!(worst_exit(1, 2), 2);
    }
}
