//! Traffic expectations: `HttpRequest` / `HttpResponse` scenario tasks, evaluated by
//! the server against the exchanges the proxy observes for the agent under test.
//!
//! An expectation names the exchanges it cares about (`match_method`, `match_path`),
//! a Rhai `script` each of them is checked with, how many must pass (`min_count`),
//! whether one success is enough or all must pass (`mode`), and how long to wait
//! (`timeout`). Evaluation here is pure; the production service feeds it exchanges
//! and records the verdict.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use moxidize_core::{
    action::TestActionType,
    err::{MoxidizeError, MoxidizeResult},
    parameters::TestParameter,
    tasks::AgentTask,
};
use rhai::Scope;
use serde_json::Value;

/// One request/response pair seen by the proxy, reduced to what scripts can look at.
#[derive(Debug, Clone, Default)]
pub struct ObservedExchange {
    /// Sequence number in the capture file; 0 when capture is off.
    pub seq: u64,
    /// Identity within the server's traffic buffer (set by it, never 0 there), so a
    /// check made on this exchange can be remembered.
    pub uid: u64,
    pub ts_ms: i64,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// Lowercase header name to its values joined with `, `.
    pub request_headers: BTreeMap<String, String>,
    pub request_json: Option<Value>,
    pub status: u16,
    pub response_headers: BTreeMap<String, String>,
    pub response_json: Option<Value>,
    /// Set when the proxy itself failed the exchange (upstream down, timeout, …).
    pub error: Option<String>,
}

/// An expectation that was resolved by an exchange or by its deadline.
#[derive(Debug, Clone)]
pub struct ExpectationResult {
    pub task_id: u32,
    pub action: String,
    pub ok: bool,
    pub error: Option<String>,
}

// ── Rhai ──────────────────────────────────────────────────────────────────────

/// Longest string a script may build or hold, `body` of a captured exchange included. A response
/// body above it makes any script that touches `body` fail with "Length of string too large".
const MAX_SCRIPT_STRING_BYTES: usize = 2 * 1024 * 1024;

/// Shared engine created once; immutable after construction.
/// `rhai::Engine` is `Send + Sync` in Rhai ≥ 1.x.
pub(crate) fn rhai_engine() -> &'static rhai::Engine {
    static ENGINE: OnceLock<rhai::Engine> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let mut engine = rhai::Engine::new();
        engine.set_max_operations(10_000);
        engine.set_max_call_levels(32);
        engine.set_max_string_size(MAX_SCRIPT_STRING_BYTES);
        engine.set_max_array_size(1_024);
        engine.set_max_map_size(1_024);
        engine
    })
}

/// AST cache keyed by script source. Compiles each unique script once.
pub(crate) fn compiled_ast(script: &str) -> Result<Arc<rhai::AST>, rhai::ParseError> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<rhai::AST>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(ast) = guard.get(script) {
        return Ok(ast.clone());
    }
    let ast = Arc::new(rhai_engine().compile(script)?);
    guard.insert(script.to_string(), ast.clone());
    Ok(ast)
}

pub(crate) fn headers_to_rhai_map(headers: BTreeMap<String, String>) -> rhai::Map {
    headers
        .into_iter()
        .map(|(k, v)| (k.into(), rhai::Dynamic::from(v)))
        .collect()
}

pub(crate) fn json_to_rhai(value: Value) -> rhai::Dynamic {
    match value {
        Value::Bool(b) => rhai::Dynamic::from(b),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                rhai::Dynamic::from(i)
            } else if let Some(f) = n.as_f64() {
                rhai::Dynamic::from(f)
            } else {
                rhai::Dynamic::UNIT
            }
        }
        Value::String(s) => rhai::Dynamic::from(s),
        Value::Array(arr) => {
            let v: Vec<rhai::Dynamic> = arr.into_iter().map(json_to_rhai).collect();
            rhai::Dynamic::from(v)
        }
        Value::Object(map) => {
            let m: rhai::Map = map
                .into_iter()
                .map(|(k, v)| (k.into(), json_to_rhai(v)))
                .collect();
            rhai::Dynamic::from(m)
        }
        Value::Null => rhai::Dynamic::UNIT,
    }
}

fn run_rhai_eval(scope: &mut Scope, script: &str) -> Result<(), MoxidizeError> {
    let ast = compiled_ast(script)
        .map_err(|e| MoxidizeError::InvalidInput(format!("Rhai compile error: {e}")))?;
    match rhai_engine().eval_ast_with_scope::<bool>(scope, &ast) {
        Ok(true) => Ok(()),
        Ok(false) => Err(MoxidizeError::Other("Script returned false".into())),
        Err(e) => Err(MoxidizeError::Other(e.to_string())),
    }
}

// ── Expectations ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectKind {
    /// Checks the request: `headers`, `body`, `path`, `method`, `query`.
    Request,
    /// Checks the response: `headers`, `body`, `status_code`, plus the request's
    /// `path`, `method`, `query`.
    Response,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Done as soon as `min_count` exchanges pass; fails at the deadline otherwise.
    Any,
    /// Every matching exchange must pass. Fails on the first that does not; succeeds
    /// at the deadline if at least `min_count` matched. This watches a window.
    All,
}

#[derive(Debug, Clone)]
pub struct Expectation {
    pub kind: ExpectKind,
    pub script: String,
    pub match_method: Option<String>,
    pub match_path: Option<String>,
    pub min_count: u32,
    pub mode: Mode,
    pub timeout: Duration,
    /// The run's text variables, exposed to the script as the map `vars`.
    pub vars: BTreeMap<String, String>,
}

pub(crate) fn text_param(task: &AgentTask, name: &str) -> Result<Option<String>, String> {
    match task.parameters.get(name) {
        None | Some(TestParameter::Null) => Ok(None),
        Some(p) => String::try_from(p)
            .map(Some)
            .map_err(|_| format!("parameter '{name}' must be text")),
    }
}

impl Expectation {
    pub fn from_task(task: &AgentTask) -> Result<Self, String> {
        let kind = match task.action {
            TestActionType::HttpRequest => ExpectKind::Request,
            TestActionType::HttpResponse => ExpectKind::Response,
            _ => return Err("not an HttpRequest/HttpResponse task".into()),
        };
        let script = text_param(task, "script")?
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "parameter 'script' is required".to_string())?;
        let mode = match text_param(task, "mode")?
            .as_deref()
            .map(str::to_ascii_lowercase)
        {
            None => Mode::Any,
            Some(m) if m == "any" => Mode::Any,
            Some(m) if m == "all" => Mode::All,
            Some(other) => {
                return Err(format!(
                    "parameter 'mode' must be 'any' or 'all', got '{other}'"
                ))
            }
        };
        let min_count = match task.parameters.get("min_count") {
            None | Some(TestParameter::Null) => match mode {
                Mode::Any => 1,
                Mode::All => 0,
            },
            Some(p) => u64::try_from(p)
                .ok()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| {
                    "parameter 'min_count' must be a non-negative integer".to_string()
                })?,
        };
        let timeout = match task.parameters.get("timeout") {
            None | Some(TestParameter::Null) => {
                if task.limit > 0 {
                    Duration::from_millis(task.limit as u64)
                } else {
                    Duration::from_secs(60)
                }
            }
            Some(p) => Duration::try_from(p)
                .map_err(|_| "parameter 'timeout' must be a duration such as 30s".to_string())?,
        };
        Ok(Self {
            kind,
            script,
            match_method: text_param(task, "match_method")?.map(|m| m.to_ascii_uppercase()),
            match_path: text_param(task, "match_path")?,
            min_count,
            mode,
            timeout,
            vars: BTreeMap::new(),
        })
    }

    /// Makes the run's variables available to the script as `vars.<name>`.
    pub fn with_variables(mut self, vars: &moxidize_core::variables::TestVariables) -> Self {
        self.vars = vars
            .0
            .iter()
            .filter_map(|(k, v)| String::try_from(v).ok().map(|t| (k.clone(), t)))
            .collect();
        self
    }

    fn matches(&self, ex: &ObservedExchange) -> bool {
        if let Some(m) = &self.match_method {
            if !ex.method.eq_ignore_ascii_case(m) {
                return false;
            }
        }
        if let Some(p) = &self.match_path {
            if !glob_matches(p, &ex.path) {
                return false;
            }
        }
        true
    }

    fn check(&self, ex: &ObservedExchange) -> MoxidizeResult<()> {
        // A request the proxy could not complete has no response to check.
        if self.kind == ExpectKind::Response {
            if let Some(err) = &ex.error {
                return Err(MoxidizeError::Other(format!("exchange failed: {err}")));
            }
        }
        let mut scope = Scope::new();
        let (headers, body) = match self.kind {
            ExpectKind::Request => (&ex.request_headers, &ex.request_json),
            ExpectKind::Response => (&ex.response_headers, &ex.response_json),
        };
        scope.set_value("headers", headers_to_rhai_map(headers.clone()));
        if let Some(b) = body {
            scope.set_value("body", json_to_rhai(b.clone()));
        }
        if self.kind == ExpectKind::Response {
            scope.set_value("status_code", ex.status as i64);
        }
        let vars: rhai::Map = self
            .vars
            .iter()
            .map(|(k, v)| (k.as_str().into(), rhai::Dynamic::from(v.clone())))
            .collect();
        scope.set_value("vars", vars);
        scope.set_value("path", ex.path.clone());
        scope.set_value("method", ex.method.clone());
        scope.set_value("query", ex.query.clone().unwrap_or_default());
        run_rhai_eval(&mut scope, &self.script)
    }
}

/// What an expectation concluded and the exchanges it rests on.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Outcome {
    pub matched: u32,
    pub passed: u32,
    pub failed: u32,
    /// Capture sequence numbers of exchanges that passed (capped).
    pub passing_seqs: Vec<u64>,
    /// Capture sequence numbers of exchanges that failed the script (capped).
    pub failing_seqs: Vec<u64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pending,
    Pass(Outcome),
    Fail(Outcome),
}

const MAX_EVIDENCE: usize = 20;

/// Decides an expectation from the exchanges seen so far.
///
/// `started_at` is when the expectation's window opened (its phase became active);
/// the deadline is `started_at + timeout`. `exchanges` are oldest first.
pub fn evaluate(
    exp: &Expectation,
    exchanges: &[&ObservedExchange],
    started_at: i64,
    now: i64,
) -> Verdict {
    evaluate_cached(exp, exchanges, started_at, now, &mut CheckCache::default())
}

/// What `Expectation::check` concluded for exchanges already seen, by `uid`: a check
/// depends on the exchange alone, so evaluating again after one more arrives does not
/// run every script again. One cache belongs to one expectation.
#[derive(Debug, Clone, Default)]
pub struct CheckCache {
    results: HashMap<u64, Result<(), String>>,
    runs: usize,
}

impl CheckCache {
    /// How many checks actually ran (not served from memory).
    pub fn runs(&self) -> usize {
        self.runs
    }

    fn check(&mut self, exp: &Expectation, ex: &ObservedExchange) -> Result<(), String> {
        if ex.uid != 0 {
            if let Some(known) = self.results.get(&ex.uid) {
                return known.clone();
            }
        }
        self.runs += 1;
        let result = exp.check(ex).map_err(|e| e.to_string());
        if ex.uid != 0 {
            self.results.insert(ex.uid, result.clone());
        }
        result
    }
}

/// `evaluate`, remembering each exchange's check in `cache`.
pub fn evaluate_cached(
    exp: &Expectation,
    exchanges: &[&ObservedExchange],
    started_at: i64,
    now: i64,
    cache: &mut CheckCache,
) -> Verdict {
    let deadline = started_at.saturating_add(exp.timeout.as_millis() as i64);
    let expired = now >= deadline;
    let mut out = Outcome::default();
    let mut last_failure: Option<String> = None;
    for ex in exchanges.iter().filter(|e| exp.matches(e)) {
        out.matched += 1;
        match cache.check(exp, ex) {
            Ok(()) => {
                out.passed += 1;
                if out.passing_seqs.len() < MAX_EVIDENCE {
                    out.passing_seqs.push(ex.seq);
                }
            }
            Err(e) => {
                out.failed += 1;
                if out.failing_seqs.len() < MAX_EVIDENCE {
                    out.failing_seqs.push(ex.seq);
                }
                last_failure = Some(format!("{} {} → {}", ex.method, ex.path, e));
                if exp.mode == Mode::All {
                    out.message = format!(
                        "an exchange did not satisfy the expectation: {}",
                        last_failure.as_deref().unwrap_or("")
                    );
                    return Verdict::Fail(out);
                }
            }
        }
        if exp.mode == Mode::Any && out.passed >= exp.min_count && exp.min_count > 0 {
            out.message = format!(
                "{} of {} required exchange(s) passed",
                out.passed, exp.min_count
            );
            return Verdict::Pass(out);
        }
    }
    if !expired {
        return Verdict::Pending;
    }
    let secs = exp.timeout.as_secs_f64();
    match exp.mode {
        Mode::All if out.passed >= exp.min_count => {
            out.message = format!(
                "all {} matching exchange(s) passed over {:.0}s (at least {} required)",
                out.matched, secs, exp.min_count
            );
            Verdict::Pass(out)
        }
        Mode::Any if exp.min_count == 0 => {
            out.message = "no exchanges required".into();
            Verdict::Pass(out)
        }
        _ => {
            out.message = format!(
                "timed out after {:.0}s: {} of {} required exchange(s) passed ({} matched{}){}",
                secs,
                out.passed,
                exp.min_count,
                out.matched,
                exp.match_path
                    .as_deref()
                    .map(|p| format!(" path '{p}'"))
                    .unwrap_or_default(),
                last_failure
                    .map(|f| format!("; last failure: {f}"))
                    .unwrap_or_default(),
            );
            Verdict::Fail(out)
        }
    }
}

/// `*` matches any run of characters, `?` any single one. Case-sensitive: paths are.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::parameters::{TestParameter, TestParameters};
    use serde_json::json;

    #[test]
    fn scripts_can_read_a_body_holding_a_string_beyond_64_kib() {
        let mut scope = Scope::new();
        scope.push(
            "body",
            json_to_rhai(json!({"agent": "a1", "blob": "x".repeat(1_500_000)})),
        );
        run_rhai_eval(
            &mut scope,
            r#"("agent" in body) && body.blob.len() == 1500000"#,
        )
        .expect("a 1.5 MB string field is within the script string limit");
    }

    #[test]
    fn scripts_cannot_hold_strings_beyond_the_limit() {
        let mut scope = Scope::new();
        scope.push(
            "body",
            json_to_rhai(json!({"blob": "x".repeat(MAX_SCRIPT_STRING_BYTES + 1)})),
        );
        let err = run_rhai_eval(&mut scope, "body.blob.len() > 0").unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
    }

    fn task(action: TestActionType, params: &[(&str, TestParameter)]) -> AgentTask {
        let mut p = TestParameters::new();
        for (k, v) in params {
            p.insert(k, v.clone());
        }
        AgentTask {
            id: 1,
            action,
            parameters: p,
            limit: 60_000,
            ..Default::default()
        }
    }

    fn text(s: &str) -> TestParameter {
        TestParameter::Text(s.to_string())
    }

    fn ex(seq: u64, method: &str, path: &str, status: u16) -> ObservedExchange {
        ObservedExchange {
            seq,
            ts_ms: 0,
            method: method.into(),
            path: path.into(),
            status,
            ..Default::default()
        }
    }

    fn exp(params: &[(&str, TestParameter)]) -> Expectation {
        Expectation::from_task(&task(TestActionType::HttpResponse, params)).unwrap()
    }

    fn refs(v: &[ObservedExchange]) -> Vec<&ObservedExchange> {
        v.iter().collect()
    }

    #[test]
    fn glob_handles_star_and_question_mark() {
        assert!(glob_matches("/api/*", "/api/config"));
        assert!(glob_matches(
            "/api/task/*/upload/*",
            "/api/task/7/upload/a.log"
        ));
        assert!(glob_matches("/a?c", "/abc"));
        assert!(glob_matches("*", ""));
        assert!(!glob_matches("/api/config", "/api/config/x"));
        assert!(!glob_matches("/a?c", "/ac"));
        assert!(glob_matches("*config", "/api/config"));
    }

    #[test]
    fn parameters_are_parsed_with_defaults() {
        let e = exp(&[("script", text("true"))]);
        assert_eq!((e.mode, e.min_count), (Mode::Any, 1));
        assert_eq!(
            e.timeout,
            Duration::from_secs(60),
            "falls back to the phase timeout"
        );
        let e = exp(&[
            ("script", text("true")),
            ("mode", text("ALL")),
            ("min_count", TestParameter::U64(3)),
            ("timeout", text("30s")),
            ("match_method", text("post")),
            ("match_path", text("/api/*")),
        ]);
        assert_eq!((e.mode, e.min_count), (Mode::All, 3));
        assert_eq!(e.timeout, Duration::from_secs(30));
        assert_eq!(e.match_method.as_deref(), Some("POST"));
        let all_default = exp(&[("script", text("true")), ("mode", text("all"))]);
        assert_eq!(
            all_default.min_count, 0,
            "'all' defaults to watching a window"
        );
    }

    #[test]
    fn bad_parameters_are_errors_not_hangs() {
        let t = |p: &[(&str, TestParameter)]| {
            Expectation::from_task(&task(TestActionType::HttpRequest, p))
        };
        assert!(t(&[]).unwrap_err().contains("script"));
        assert!(t(&[("script", text("  "))]).unwrap_err().contains("script"));
        assert!(t(&[("script", text("true")), ("mode", text("some"))])
            .unwrap_err()
            .contains("mode"));
        assert!(t(&[("script", text("true")), ("min_count", text("many"))])
            .unwrap_err()
            .contains("min_count"));
        assert!(Expectation::from_task(&task(
            TestActionType::Install,
            &[("script", text("true"))]
        ))
        .is_err());
    }

    #[test]
    fn should_run_each_check_once_however_often_the_expectation_is_evaluated() {
        let e = exp(&[
            ("script", text("status_code == 200")),
            ("mode", text("all")),
            ("timeout", text("30s")),
        ]);
        let identified = |n: u64, status: u16| ObservedExchange {
            uid: n,
            ..ex(n, "GET", "/api/x", status)
        };
        let mut cache = CheckCache::default();
        let mut seen = vec![identified(1, 200), identified(2, 200), identified(3, 200)];
        assert_eq!(
            evaluate_cached(&e, &refs(&seen), 0, 1_000, &mut cache),
            Verdict::Pending
        );
        assert_eq!(cache.runs(), 3);

        seen.push(identified(4, 200));
        assert_eq!(
            evaluate_cached(&e, &refs(&seen), 0, 1_000, &mut cache),
            Verdict::Pending
        );
        assert_eq!(cache.runs(), 4, "the first three were remembered");

        // Remembered failures still fail, with the same message as an uncached run.
        seen.push(identified(5, 500));
        let cached = evaluate_cached(&e, &refs(&seen), 0, 1_000, &mut cache);
        assert_eq!(cached, evaluate(&e, &refs(&seen), 0, 1_000));
        assert!(matches!(cached, Verdict::Fail(_)));
    }

    #[test]
    fn an_exchange_without_an_id_is_always_checked() {
        let e = exp(&[("script", text("status_code == 200"))]);
        let seen = vec![ex(1, "GET", "/api/x", 200)];
        let mut cache = CheckCache::default();
        evaluate_cached(&e, &refs(&seen), 0, 1_000, &mut cache);
        evaluate_cached(&e, &refs(&seen), 0, 1_000, &mut cache);
        assert_eq!(cache.runs(), 2);
    }

    #[test]
    fn any_passes_as_soon_as_enough_exchanges_pass() {
        let e = exp(&[
            ("script", text("status_code == 200")),
            ("min_count", TestParameter::U64(2)),
        ]);
        let seen = vec![ex(1, "POST", "/api/config", 200)];
        assert_eq!(evaluate(&e, &refs(&seen), 0, 1_000), Verdict::Pending);
        let seen = vec![
            ex(1, "POST", "/api/config", 200),
            ex(2, "POST", "/api/config", 200),
        ];
        match evaluate(&e, &refs(&seen), 0, 1_000) {
            Verdict::Pass(o) => assert_eq!((o.passed, o.passing_seqs), (2, vec![1, 2])),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn any_fails_at_the_deadline_and_says_why() {
        let e = exp(&[
            ("script", text("status_code == 200")),
            ("timeout", text("10s")),
            ("match_path", text("/api/register")),
        ]);
        let seen = vec![
            ex(4, "POST", "/api/register", 401),
            ex(5, "POST", "/api/config", 200),
        ];
        assert_eq!(evaluate(&e, &refs(&seen), 0, 9_999), Verdict::Pending);
        match evaluate(&e, &refs(&seen), 0, 10_000) {
            Verdict::Fail(o) => {
                assert_eq!((o.matched, o.passed, o.failed), (1, 0, 1));
                assert_eq!(o.failing_seqs, vec![4]);
                assert!(o.message.contains("timed out after 10s"), "{}", o.message);
                assert!(o.message.contains("/api/register"), "{}", o.message);
                assert!(o.message.contains("last failure"), "{}", o.message);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn matchers_ignore_other_traffic() {
        let e = exp(&[
            ("script", text("true")),
            ("match_method", text("GET")),
            ("match_path", text("/api/tasks/*")),
        ]);
        let seen = vec![
            ex(1, "POST", "/api/tasks/pending", 200),
            ex(2, "GET", "/api/config", 200),
        ];
        assert_eq!(evaluate(&e, &refs(&seen), 0, 0), Verdict::Pending);
        let seen = vec![ex(3, "GET", "/api/tasks/pending", 200)];
        assert!(matches!(evaluate(&e, &refs(&seen), 0, 0), Verdict::Pass(_)));
    }

    #[test]
    fn all_fails_on_the_first_bad_exchange_even_before_the_deadline() {
        let e = exp(&[
            ("script", text("status_code < 500")),
            ("mode", text("all")),
            ("timeout", text("60s")),
        ]);
        let seen = vec![
            ex(1, "GET", "/a", 200),
            ex(2, "GET", "/b", 502),
            ex(3, "GET", "/c", 200),
        ];
        match evaluate(&e, &refs(&seen), 0, 1) {
            Verdict::Fail(o) => {
                assert_eq!(o.failing_seqs, vec![2]);
                assert!(o.message.contains("/b"), "{}", o.message);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn all_waits_for_the_window_then_passes() {
        let e = exp(&[
            ("script", text("status_code < 500")),
            ("mode", text("all")),
            ("timeout", text("60s")),
        ]);
        let seen = vec![ex(1, "GET", "/a", 200), ex(2, "GET", "/b", 204)];
        assert_eq!(
            evaluate(&e, &refs(&seen), 0, 59_000),
            Verdict::Pending,
            "must keep watching"
        );
        assert!(matches!(
            evaluate(&e, &refs(&seen), 0, 60_000),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn all_with_a_minimum_fails_if_too_few_matched() {
        let e = exp(&[
            ("script", text("true")),
            ("mode", text("all")),
            ("min_count", TestParameter::U64(3)),
            ("timeout", text("5s")),
        ]);
        let seen = vec![ex(1, "GET", "/a", 200)];
        assert!(matches!(
            evaluate(&e, &refs(&seen), 0, 5_000),
            Verdict::Fail(_)
        ));
    }

    #[test]
    fn request_scripts_see_request_fields_and_response_scripts_see_the_response() {
        let mut x = ex(1, "POST", "/api/register", 200);
        x.query = Some("a=1".into());
        x.request_headers.insert("x-client-id".into(), "abc".into());
        x.request_json = Some(json!({"computer": "host1"}));
        x.response_headers
            .insert("via".into(), "1.1 moxidize".into());
        x.response_json = Some(json!({"agent": "abc", "n": [1, 2]}));
        let seen = vec![x];

        let req = Expectation::from_task(&task(
            TestActionType::HttpRequest,
            &[(
                "script",
                text(r#"headers["x-client-id"] == "abc" && body.computer == "host1" && path == "/api/register" && method == "POST" && query == "a=1""#),
            )],
        ))
        .unwrap();
        assert!(matches!(
            evaluate(&req, &refs(&seen), 0, 0),
            Verdict::Pass(_)
        ));

        let resp = exp(&[(
            "script",
            text(
                r#"status_code == 200 && body.agent == "abc" && body.n.len() == 2 && headers["via"] == "1.1 moxidize""#,
            ),
        )]);
        assert!(matches!(
            evaluate(&resp, &refs(&seen), 0, 0),
            Verdict::Pass(_)
        ));
    }

    #[test]
    fn scripts_can_read_the_run_variables_from_vars() {
        let mut v = moxidize_core::variables::TestVariables::default();
        v.0.insert("version".into(), text("1.2\"3"));
        let e = exp(&[("script", text("vars.version == \"1.2\\\"3\""))]).with_variables(&v);
        let x = ex(1, "GET", "/a", 200);
        assert!(e.check(&x).is_ok());
    }

    #[test]
    fn a_script_that_errors_counts_as_a_failure_not_a_crash() {
        let e = exp(&[
            ("script", text("body.missing.field == 1")),
            ("timeout", text("1s")),
        ]);
        let seen = vec![ex(1, "GET", "/a", 200)];
        assert!(matches!(
            evaluate(&e, &refs(&seen), 0, 1_000),
            Verdict::Fail(_)
        ));
        let bad = exp(&[
            ("script", text("this is not rhai (")),
            ("timeout", text("1s")),
        ]);
        assert!(matches!(
            evaluate(&bad, &refs(&seen), 0, 1_000),
            Verdict::Fail(_)
        ));
    }

    #[test]
    fn a_failed_exchange_never_satisfies_a_response_expectation() {
        let mut x = ex(1, "GET", "/a", 502);
        x.error = Some("connection refused".into());
        let e = exp(&[("script", text("true")), ("timeout", text("1s"))]);
        match evaluate(&e, &refs(&[x]), 0, 1_000) {
            Verdict::Fail(o) => assert!(o.message.contains("connection refused"), "{}", o.message),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn evidence_lists_are_capped() {
        let e = exp(&[
            ("script", text("true")),
            ("mode", text("all")),
            ("timeout", text("1s")),
        ]);
        let seen: Vec<_> = (0..100).map(|i| ex(i, "GET", "/a", 200)).collect();
        match evaluate(&e, &refs(&seen), 0, 1_000) {
            Verdict::Pass(o) => assert_eq!((o.passed, o.passing_seqs.len()), (100, MAX_EVIDENCE)),
            other => panic!("{other:?}"),
        }
    }
}
