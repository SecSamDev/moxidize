//! HTTP mock rules: `HttpMock` / `HttpMockClear` scenario tasks, applied by the server.
//!
//! An `HttpMock` phase installs a rule the proxy answers matching requests with instead
//! of forwarding them. Rules stay active until replaced (same name), cleared by an
//! `HttpMockClear` phase, or the run ends. A rule answers either with a fixed reply
//! (`status`, `headers`, `body` / `body_file`) or with a Rhai `script` that returns
//! `#{status, headers, body}`. Everything here is pure: the production service owns the
//! rules (on the run) and calls in with the request.
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use moxidize_core::{
    action::TestActionType, api::agent::ConnectAgent, parameters::TestParameter, tasks::AgentTask,
};
use rhai::Scope;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::expectations::{
    compiled_ast, glob_matches, headers_to_rhai_map, json_to_rhai, rhai_engine, text_param,
};

/// How the proxy treats a run's traffic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MockMode {
    /// Everything is forwarded; rules are ignored.
    #[default]
    Off,
    /// A request a rule matches is answered by it; the rest is forwarded.
    Stub,
    /// Every request is answered by a rule or refused; nothing is forwarded.
    Only,
}

impl MockMode {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Ok(Self::Off),
            "stub" => Ok(Self::Stub),
            "only" => Ok(Self::Only),
            other => Err(format!(
                "parameter 'mock_mode' must be off, stub or only, got '{other}'"
            )),
        }
    }
}

/// A rule as declared by an `HttpMock` task, plus where it was activated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MockRule {
    pub name: String,
    /// The machine (its hostname, or its agent id when unknown) whose copy of the `HttpMock`
    /// task installed the rule: it answers that machine only. `None` for a rule installed once
    /// for the whole run. Two machines installing the same name keep separate rules.
    #[serde(default)]
    pub agent: Option<String>,
    pub scene: u32,
    pub phase: u32,
    pub match_method: Option<String>,
    pub match_path: Option<String>,
    /// Rhai: extra condition, must return `true`.
    pub match_script: Option<String>,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Option<String>,
    /// A file of the server's file store, used as the body.
    pub body_file: Option<String>,
    /// Rhai: builds the reply; wins over the fixed one.
    pub script: Option<String>,
    /// Rhai: the request is forwarded as usual and this edits the upstream reply (`response`)
    /// before it goes back to the node. A rule with a `patch` never answers by itself.
    #[serde(default)]
    pub patch: Option<String>,
    pub delay_ms: u64,
    /// Answers this many requests, then stops matching.
    pub times: Option<u32>,
}

/// Files of the server's file store used as mock bodies, read once and kept while the
/// file on disk is unchanged, so answering a request does not read a file every time.
#[derive(Default)]
pub struct MockFiles {
    files: Mutex<HashMap<std::path::PathBuf, CachedFile>>,
}

struct CachedFile {
    modified: Option<SystemTime>,
    len: u64,
    bytes: Arc<Vec<u8>>,
}

impl MockFiles {
    /// The contents of `name` in the file store under `workspace`, or `None` when it is
    /// not there or cannot be read. Does file I/O: call it without any lock held.
    pub fn load(&self, workspace: &Path, name: &str) -> Option<Arc<Vec<u8>>> {
        let path = crate::paths::find_in_workspace(workspace, name)?;
        let meta = std::fs::metadata(&path).ok()?;
        let (modified, len) = (meta.modified().ok(), meta.len());
        let mut files = self.files.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(known) = files.get(&path) {
            if known.modified == modified && known.len == len {
                return Some(known.bytes.clone());
            }
        }
        let bytes = Arc::new(std::fs::read(&path).ok()?);
        files.insert(
            path,
            CachedFile {
                modified,
                len,
                bytes: bytes.clone(),
            },
        );
        Some(bytes)
    }
}

/// The rules of one run and the counters scripts and `times` rely on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunMocks {
    /// Newest first: the first rule that matches answers.
    pub rules: Vec<MockRule>,
    pub hits: BTreeMap<String, u64>,
    pub state: BTreeMap<String, Value>,
}

impl RunMocks {
    /// Installs `rule`, replacing the one with its name.
    pub fn install(&mut self, rule: MockRule) {
        let key = rule.key();
        self.rules.retain(|r| r.key() != key);
        self.hits.remove(&key);
        self.state.remove(&key);
        self.rules.insert(0, rule);
    }

    /// Removes the named rules, or all of them when `names` is empty. With `agent` (a machine's
    /// own `HttpMockClear`) only the rules that machine installed go; without it, every rule of
    /// that name goes, whoever installed it.
    pub fn clear(&mut self, names: &[String], agent: Option<&str>) {
        let goes = |r: &MockRule| {
            (names.is_empty() || names.contains(&r.name))
                && agent.map_or(true, |a| r.agent.as_deref() == Some(a))
        };
        let gone: Vec<String> = self
            .rules
            .iter()
            .filter(|r| goes(r))
            .map(MockRule::key)
            .collect();
        self.rules.retain(|r| !goes(r));
        for key in gone {
            self.hits.remove(&key);
            self.state.remove(&key);
        }
        if self.rules.is_empty() {
            self.hits.clear();
            self.state.clear();
        }
    }
}

fn number_param(task: &AgentTask, name: &str) -> Result<Option<u64>, String> {
    match task.parameters.get(name) {
        None | Some(TestParameter::Null) => Ok(None),
        Some(p) => u64::try_from(p)
            .map(Some)
            .map_err(|_| format!("parameter '{name}' must be a non-negative integer")),
    }
}

impl MockRule {
    /// Identity of the rule: its name, and the machine it is for when it has one.
    pub fn key(&self) -> String {
        match &self.agent {
            Some(agent) => format!("{}@{agent}", self.name),
            None => self.name.clone(),
        }
    }

    /// `name` is the custom action's name, so a later phase can replace or clear it.
    pub fn from_task(task: &AgentTask, name: &str) -> Result<Self, String> {
        if task.action != TestActionType::HttpMock {
            return Err("not an HttpMock task".into());
        }
        let status = number_param(task, "status")?.unwrap_or(200);
        if !(100..=599).contains(&status) {
            return Err(format!("parameter 'status' must be 100-599, got {status}"));
        }
        let mut headers = BTreeMap::new();
        match task.parameters.get("headers") {
            None | Some(TestParameter::Null) => {}
            Some(TestParameter::Obj(map)) => {
                for (k, v) in map {
                    let v =
                        String::try_from(v).map_err(|_| format!("header '{k}' must be text"))?;
                    headers.insert(k.clone(), v);
                }
            }
            Some(_) => return Err("parameter 'headers' must be a map".into()),
        }
        let delay_ms = match task.parameters.get("delay") {
            None | Some(TestParameter::Null) => 0,
            Some(p) => Duration::try_from(p)
                .map_err(|_| "parameter 'delay' must be a duration such as 2s".to_string())?
                .as_millis() as u64,
        };
        let rule = Self {
            name: name.to_string(),
            agent: None,
            scene: task.scene_id,
            phase: task.phase_index,
            match_method: text_param(task, "match_method")?.map(|m| m.to_ascii_uppercase()),
            match_path: text_param(task, "match_path")?,
            match_script: text_param(task, "match")?.filter(|s| !s.trim().is_empty()),
            status: status as u16,
            headers,
            body: text_param(task, "body")?,
            body_file: text_param(task, "body_file")?,
            script: text_param(task, "script")?.filter(|s| !s.trim().is_empty()),
            patch: text_param(task, "patch")?.filter(|s| !s.trim().is_empty()),
            delay_ms,
            times: number_param(task, "times")?.map(|n| n as u32),
        };
        if rule.body.is_some() && rule.body_file.is_some() {
            return Err("use either 'body' or 'body_file', not both".into());
        }
        if rule.patch.is_some()
            && (rule.script.is_some()
                || rule.body.is_some()
                || rule.body_file.is_some()
                || task.parameters.get("status").is_some())
        {
            return Err(
                "'patch' edits the upstream reply: it cannot be combined with 'script', 'body', 'body_file' or 'status'"
                    .into(),
            );
        }
        // A script that does not compile fails the phase now, not at the first request.
        for script in [&rule.match_script, &rule.script, &rule.patch]
            .into_iter()
            .flatten()
        {
            compiled_ast(script).map_err(|e| format!("Rhai compile error: {e}"))?;
        }
        Ok(rule)
    }
}

/// Names of the rules an `HttpMockClear` task removes (none listed: all).
pub fn clear_names(task: &AgentTask) -> Result<Vec<String>, String> {
    match task.parameters.get("rules") {
        None | Some(TestParameter::Null) => Ok(Vec::new()),
        Some(TestParameter::Vec(items)) => items
            .iter()
            .map(|i| String::try_from(i).map_err(|_| "parameter 'rules' must list names".into()))
            .collect(),
        Some(p) => String::try_from(p)
            .map(|n| vec![n])
            .map_err(|_| "parameter 'rules' must be a name or a list of names".into()),
    }
}

/// The request being answered, reduced to what rules can look at.
#[derive(Debug, Clone, Default)]
pub struct MockRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// Lowercase name to values joined with `, `.
    pub headers: BTreeMap<String, String>,
    pub json: Option<Value>,
}

/// Who sent it and where the run is, for rules that answer nodes differently.
#[derive(Debug, Clone)]
pub struct MockContext<'a> {
    pub agent: &'a ConnectAgent,
    pub run_id: &'a str,
    pub scene: u32,
    pub phase: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub delay: Duration,
    pub rule: String,
    pub hit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockDecision {
    /// No rule matched.
    NoMatch,
    Reply(MockReply),
    /// A rule matched but could not answer (a script error, an unreadable file).
    Failed {
        rule: String,
        message: String,
    },
}

fn agent_map(agent: &ConnectAgent) -> rhai::Map {
    let mut m = rhai::Map::new();
    m.insert("id".into(), agent.id.clone().into());
    m.insert("hostname".into(), agent.hostname.clone().into());
    m.insert(
        "os".into(),
        format!("{:?}", agent.os).to_ascii_lowercase().into(),
    );
    m.insert(
        "arch".into(),
        format!("{:?}", agent.arch).to_ascii_lowercase().into(),
    );
    m.insert("ip".into(), agent.ip.clone().into());
    let tags: Vec<rhai::Dynamic> = agent.tags.iter().cloned().map(Into::into).collect();
    m.insert("tags".into(), tags.into());
    m
}

pub(crate) fn rhai_to_json(value: &rhai::Dynamic) -> Value {
    if value.is_unit() {
        Value::Null
    } else if let Ok(b) = value.as_bool() {
        Value::Bool(b)
    } else if let Ok(i) = value.as_int() {
        Value::from(i)
    } else if let Ok(f) = value.as_float() {
        serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
    } else if let Some(s) = value.clone().try_cast::<String>() {
        Value::String(s)
    } else if let Some(a) = value.clone().try_cast::<rhai::Array>() {
        Value::Array(a.iter().map(rhai_to_json).collect())
    } else if let Some(m) = value.clone().try_cast::<rhai::Map>() {
        Value::Object(
            m.iter()
                .map(|(k, v)| (k.to_string(), rhai_to_json(v)))
                .collect(),
        )
    } else {
        Value::String(value.to_string())
    }
}

fn request_scope(req: &MockRequest, ctx: &MockContext) -> Scope<'static> {
    let mut scope = Scope::new();
    scope.push("method", req.method.clone());
    scope.push("path", req.path.clone());
    scope.push("query", req.query.clone().unwrap_or_default());
    scope.push("headers", headers_to_rhai_map(req.headers.clone()));
    if let Some(b) = &req.json {
        scope.push("body", json_to_rhai(b.clone()));
    }
    scope.push("agent", agent_map(ctx.agent));
    let mut run = rhai::Map::new();
    run.insert("id".into(), ctx.run_id.to_string().into());
    run.insert("scene".into(), (ctx.scene as i64).into());
    run.insert("phase".into(), (ctx.phase as i64).into());
    scope.push("run", run);
    scope
}

fn matches(rule: &MockRule, req: &MockRequest, ctx: &MockContext) -> bool {
    if let Some(machine) = &rule.agent {
        if !ctx.agent.hostname.eq_ignore_ascii_case(machine) && &ctx.agent.id != machine {
            return false;
        }
    }
    if let Some(m) = &rule.match_method {
        if !req.method.eq_ignore_ascii_case(m) {
            return false;
        }
    }
    if let Some(p) = &rule.match_path {
        if !glob_matches(p, &req.path) {
            return false;
        }
    }
    let Some(script) = &rule.match_script else {
        return true;
    };
    let Ok(ast) = compiled_ast(script) else {
        return false;
    };
    let mut scope = request_scope(req, ctx);
    // A condition that errors does not match: the next rule gets a chance.
    rhai_engine()
        .eval_ast_with_scope::<bool>(&mut scope, &ast)
        .unwrap_or(false)
}

/// Text of a body value: strings as they are, anything else as JSON.
fn body_bytes(value: &rhai::Dynamic) -> Vec<u8> {
    match value.clone().try_cast::<String>() {
        Some(s) => s.into_bytes(),
        None if value.is_unit() => Vec::new(),
        None => rhai_to_json(value).to_string().into_bytes(),
    }
}

fn script_reply(
    rule: &MockRule,
    script: &str,
    req: &MockRequest,
    ctx: &MockContext,
    hit: u64,
    state: &mut Value,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    let ast = compiled_ast(script).map_err(|e| format!("Rhai compile error: {e}"))?;
    let mut scope = request_scope(req, ctx);
    scope.push("hit", hit as i64);
    scope.push("state", json_to_rhai(state.clone()));
    scope.push("rule", rule.name.clone());
    let out: rhai::Dynamic = rhai_engine()
        .eval_ast_with_scope(&mut scope, &ast)
        .map_err(|e| e.to_string())?;
    if let Some(new_state) = scope.get_value::<rhai::Dynamic>("state") {
        *state = rhai_to_json(&new_state);
    }
    let map = out
        .try_cast::<rhai::Map>()
        .ok_or("the script must return a map like #{status: 200, body: \"...\"}")?;
    let status = match map.get("status") {
        None => rule.status as i64,
        Some(s) => s.as_int().map_err(|_| "'status' must be an integer")?,
    };
    if !(100..=599).contains(&status) {
        return Err(format!("'status' must be 100-599, got {status}"));
    }
    let mut headers: Vec<(String, String)> = rule
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(h) = map.get("headers") {
        let hm = h
            .clone()
            .try_cast::<rhai::Map>()
            .ok_or("'headers' must be a map")?;
        for (k, v) in hm {
            headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&k));
            headers.push((k.to_string(), v.to_string()));
        }
    }
    let body = map.get("body").map(body_bytes).unwrap_or_default();
    Ok((status as u16, headers, body))
}

/// The upstream reply a `patch` rule sees as `response` and may edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamReply {
    pub status: u16,
    /// Lowercase names, values as sent.
    pub headers: Vec<(String, String)>,
    /// Already decoded (no `content-encoding`).
    pub body: Vec<u8>,
}

/// A `patch` rule that failed, so the node gets an error instead of a half-edited reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchFailure {
    pub rule: String,
    pub message: String,
}

fn reply_to_rhai(reply: &UpstreamReply) -> rhai::Map {
    let mut m = rhai::Map::new();
    m.insert("status".into(), (reply.status as i64).into());
    let mut headers = rhai::Map::new();
    for (n, v) in &reply.headers {
        headers.insert(n.to_ascii_lowercase().into(), v.clone().into());
    }
    m.insert("headers".into(), headers.into());
    let body = match serde_json::from_slice::<Value>(&reply.body) {
        Ok(json) => json_to_rhai(json),
        Err(_) => String::from_utf8_lossy(&reply.body).into_owned().into(),
    };
    m.insert("body".into(), body);
    m
}

fn reply_from_rhai(value: rhai::Dynamic, before: &UpstreamReply) -> Result<UpstreamReply, String> {
    let map = value
        .try_cast::<rhai::Map>()
        .ok_or("'response' must stay a map")?;
    let status = match map.get("status") {
        None => before.status as i64,
        Some(s) => s
            .as_int()
            .map_err(|_| "'response.status' must be an integer")?,
    };
    if !(100..=599).contains(&status) {
        return Err(format!("'response.status' must be 100-599, got {status}"));
    }
    let headers = match map.get("headers") {
        None => before.headers.clone(),
        Some(h) => h
            .clone()
            .try_cast::<rhai::Map>()
            .ok_or("'response.headers' must be a map")?
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let body = map.get("body").map(body_bytes).unwrap_or_default();
    Ok(UpstreamReply {
        status: status as u16,
        headers,
        body,
    })
}

/// Runs the matching `patch` rules (oldest first, so a newer rule sees the older one's edit)
/// over the upstream `reply`. Returns the names of the rules that ran and the edited reply;
/// `Ok(None)` when no rule matched. Counters and script state are updated in `mocks`.
pub fn patch_reply(
    mocks: &mut RunMocks,
    req: &MockRequest,
    ctx: &MockContext,
    reply: &UpstreamReply,
) -> Result<Option<(Vec<String>, UpstreamReply)>, PatchFailure> {
    let rules: Vec<MockRule> = mocks
        .rules
        .iter()
        .rev()
        .filter(|r| {
            let spent = r
                .times
                .is_some_and(|t| mocks.hits.get(&r.key()).copied().unwrap_or(0) >= t as u64);
            !spent && r.patch.is_some() && matches(r, req, ctx)
        })
        .cloned()
        .collect();
    if rules.is_empty() {
        return Ok(None);
    }
    let mut current = reply.clone();
    let mut applied = Vec::new();
    for rule in rules {
        let fail = |message: String| PatchFailure {
            rule: rule.name.clone(),
            message,
        };
        let script = rule.patch.as_deref().unwrap_or_default();
        let ast = compiled_ast(script).map_err(|e| fail(format!("Rhai compile error: {e}")))?;
        let hit = {
            let h = mocks.hits.entry(rule.key()).or_insert(0);
            *h += 1;
            *h
        };
        let state = mocks
            .state
            .entry(rule.key())
            .or_insert_with(|| Value::Object(Default::default()));
        let mut scope = request_scope(req, ctx);
        scope.push("response", reply_to_rhai(&current));
        scope.push("hit", hit as i64);
        scope.push("state", json_to_rhai(state.clone()));
        scope.push("rule", rule.name.clone());
        rhai_engine()
            .eval_ast_with_scope::<rhai::Dynamic>(&mut scope, &ast)
            .map_err(|e| fail(e.to_string()))?;
        if let Some(new_state) = scope.get_value::<rhai::Dynamic>("state") {
            *state = rhai_to_json(&new_state);
        }
        let edited = scope
            .get_value::<rhai::Dynamic>("response")
            .ok_or_else(|| fail("the script removed 'response'".into()))?;
        current = reply_from_rhai(edited, &current).map_err(fail)?;
        applied.push(rule.name);
    }
    Ok(Some((applied, current)))
}

/// The first rule (newest first) that matches answers. `read_file` loads `body_file`
/// from the server's file store. Counters and script state are updated in `mocks`.
pub fn decide(
    mocks: &mut RunMocks,
    req: &MockRequest,
    ctx: &MockContext,
    read_file: impl Fn(&str) -> Option<Vec<u8>>,
) -> MockDecision {
    let found = mocks.rules.iter().find(|r| {
        let spent = r
            .times
            .is_some_and(|t| mocks.hits.get(&r.key()).copied().unwrap_or(0) >= t as u64);
        !spent && r.patch.is_none() && matches(r, req, ctx)
    });
    let Some(rule) = found.cloned() else {
        return MockDecision::NoMatch;
    };
    let hit = {
        let h = mocks.hits.entry(rule.key()).or_insert(0);
        *h += 1;
        *h
    };
    let fail = |message: String| MockDecision::Failed {
        rule: rule.name.clone(),
        message,
    };
    let (status, mut headers, body) = if let Some(script) = &rule.script {
        let state = mocks
            .state
            .entry(rule.key())
            .or_insert_with(|| Value::Object(Default::default()));
        match script_reply(&rule, script, req, ctx, hit, state) {
            Ok(r) => r,
            Err(e) => return fail(e),
        }
    } else {
        let body = match (&rule.body, &rule.body_file) {
            (Some(b), _) => b.clone().into_bytes(),
            (None, Some(f)) => match read_file(f) {
                Some(b) => b,
                None => return fail(format!("file '{f}' is not in the file store")),
            },
            (None, None) => Vec::new(),
        };
        let headers = rule
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        (rule.status, headers, body)
    };
    if !headers
        .iter()
        .any(|(n, _)| n.eq_ignore_ascii_case("content-type"))
        && !body.is_empty()
    {
        let guess = if serde_json::from_slice::<Value>(&body).is_ok() {
            "application/json"
        } else {
            "text/plain"
        };
        headers.push(("content-type".into(), guess.into()));
    }
    MockDecision::Reply(MockReply {
        status,
        headers,
        body,
        delay: Duration::from_millis(rule.delay_ms),
        rule: rule.name,
        hit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use moxidize_core::parameters::TestParameters;
    use serde_json::json;

    fn workspace(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mox-mockfiles-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("files")).unwrap();
        dir
    }

    #[test]
    fn a_mock_file_is_read_once_and_shared_while_unchanged() {
        let dir = workspace("shared");
        std::fs::write(dir.join("files/reply.txt"), b"one").unwrap();
        let cache = MockFiles::default();
        let first = cache.load(&dir, "reply.txt").unwrap();
        let second = cache.load(&dir, "reply.txt").unwrap();
        assert_eq!(first.as_slice(), b"one");
        assert!(Arc::ptr_eq(&first, &second), "read from disk again");
    }

    #[test]
    fn a_changed_mock_file_is_read_again() {
        let dir = workspace("changed");
        std::fs::write(dir.join("files/reply.txt"), b"one").unwrap();
        let cache = MockFiles::default();
        assert_eq!(cache.load(&dir, "reply.txt").unwrap().as_slice(), b"one");
        std::fs::write(dir.join("files/reply.txt"), b"three").unwrap();
        assert_eq!(cache.load(&dir, "reply.txt").unwrap().as_slice(), b"three");
    }

    #[test]
    fn a_missing_or_unsafe_mock_file_is_none() {
        let dir = workspace("missing");
        let cache = MockFiles::default();
        assert!(cache.load(&dir, "nope.txt").is_none());
        assert!(cache.load(&dir, "../escape.txt").is_none());
    }

    fn task(action: TestActionType, params: Vec<(&str, TestParameter)>) -> AgentTask {
        let mut parameters = TestParameters::new();
        for (k, v) in params {
            parameters.insert(k, v);
        }
        AgentTask {
            action,
            parameters,
            scene_id: 1,
            phase_index: 2,
            ..Default::default()
        }
    }

    fn text(s: &str) -> TestParameter {
        TestParameter::Text(s.into())
    }

    fn rule(params: Vec<(&str, TestParameter)>, name: &str) -> MockRule {
        MockRule::from_task(&task(TestActionType::HttpMock, params), name).unwrap()
    }

    fn agent(hostname: &str) -> ConnectAgent {
        ConnectAgent {
            id: format!("id-{hostname}"),
            hostname: hostname.into(),
            ..Default::default()
        }
    }

    fn request(method: &str, path: &str) -> MockRequest {
        MockRequest {
            method: method.into(),
            path: path.into(),
            ..Default::default()
        }
    }

    fn ask(mocks: &mut RunMocks, a: &ConnectAgent, req: &MockRequest) -> MockDecision {
        let ctx = MockContext {
            agent: a,
            run_id: "run-1",
            scene: 1,
            phase: 2,
        };
        decide(mocks, req, &ctx, |_| None)
    }

    fn reply(d: MockDecision) -> MockReply {
        match d {
            MockDecision::Reply(r) => r,
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    fn upstream(body: Value) -> UpstreamReply {
        UpstreamReply {
            status: 200,
            headers: vec![("content-type".into(), "application/json".into())],
            body: body.to_string().into_bytes(),
        }
    }

    fn patch(
        mocks: &mut RunMocks,
        a: &ConnectAgent,
        req: &MockRequest,
        reply: &UpstreamReply,
    ) -> Result<Option<(Vec<String>, UpstreamReply)>, PatchFailure> {
        let ctx = MockContext {
            agent: a,
            run_id: "run-1",
            scene: 1,
            phase: 2,
        };
        patch_reply(mocks, req, &ctx, reply)
    }

    fn json_body(r: &UpstreamReply) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }

    #[test]
    fn a_patch_edits_the_upstream_reply_and_keeps_the_rest() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![
                ("match_path", text("/endpoint/config")),
                (
                    "patch",
                    text("response.body.comm_config.sleep = 60; response.body.comm_config.random_sleep = 30;"),
                ),
            ],
            "fast-heartbeat",
        ));
        let real = upstream(json!({
            "agent_config": {"log_level": 3},
            "comm_config": {"sleep": 3600, "random_sleep": 600, "telemetry": true},
        }));
        let (names, edited) = patch(
            &mut m,
            &agent("a"),
            &request("POST", "/endpoint/config"),
            &real,
        )
        .unwrap()
        .expect("the rule matches");
        assert_eq!(names, vec!["fast-heartbeat".to_string()]);
        assert_eq!(
            json_body(&edited),
            json!({
                "agent_config": {"log_level": 3},
                "comm_config": {"sleep": 60, "random_sleep": 30, "telemetry": true},
            })
        );
        assert_eq!(edited.status, 200);
        assert_eq!(m.hits["fast-heartbeat"], 1);
    }

    #[test]
    fn a_patch_never_answers_and_does_not_match_other_paths() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![
                ("match_path", text("/endpoint/config")),
                ("patch", text("response.status = 503;")),
            ],
            "p",
        ));
        let a = agent("a");
        assert_eq!(
            ask(&mut m, &a, &request("POST", "/endpoint/config")),
            MockDecision::NoMatch,
            "a patch rule must leave the request to the upstream"
        );
        let real = upstream(json!({}));
        assert!(
            patch(&mut m, &a, &request("POST", "/endpoint/other"), &real)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn patches_apply_oldest_first_and_can_change_status_headers_and_state() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![(
                "patch",
                text("response.body.n = 1; response.headers[\"x-a\"] = \"1\";"),
            )],
            "a",
        ));
        m.install(rule(
            vec![(
                "patch",
                text("response.body.n += 1; response.status = 202; state.seen = hit;"),
            )],
            "b",
        ));
        let (names, edited) = patch(
            &mut m,
            &agent("a"),
            &request("GET", "/"),
            &upstream(json!({})),
        )
        .unwrap()
        .unwrap();
        assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(json_body(&edited), json!({"n": 2}));
        assert_eq!(edited.status, 202);
        assert!(edited.headers.iter().any(|(n, v)| n == "x-a" && v == "1"));
        assert_eq!(m.state["b"], json!({"seen": 1}));
    }

    #[test]
    fn a_patch_that_fails_names_its_rule() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![("patch", text("response.body.missing.deep = 1;"))],
            "broken",
        ));
        let err = patch(
            &mut m,
            &agent("a"),
            &request("GET", "/"),
            &upstream(json!({"a": 1})),
        )
        .unwrap_err();
        assert_eq!(err.rule, "broken");
        assert!(!err.message.is_empty());
    }

    #[test]
    fn a_text_reply_is_patched_as_text() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![("patch", text("response.body = response.body + \"!\";"))],
            "bang",
        ));
        let real = UpstreamReply {
            status: 200,
            headers: vec![],
            body: b"hello".to_vec(),
        };
        let (_, edited) = patch(&mut m, &agent("a"), &request("GET", "/"), &real)
            .unwrap()
            .unwrap();
        assert_eq!(edited.body, b"hello!".to_vec());
    }

    #[test]
    fn times_limits_how_many_replies_a_patch_edits() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![
                ("patch", text("response.body.x = 1;")),
                ("times", TestParameter::U64(1)),
            ],
            "once",
        ));
        let a = agent("a");
        let real = upstream(json!({}));
        assert!(patch(&mut m, &a, &request("GET", "/"), &real)
            .unwrap()
            .is_some());
        assert!(patch(&mut m, &a, &request("GET", "/"), &real)
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_patch_cannot_be_combined_with_a_fixed_or_scripted_reply() {
        for (name, other) in [
            ("body", text("x")),
            ("script", text("#{}")),
            ("status", TestParameter::U64(200)),
        ] {
            let t = task(
                TestActionType::HttpMock,
                vec![("patch", text("response.status = 200;")), (name, other)],
            );
            let err = MockRule::from_task(&t, "p").unwrap_err();
            assert!(err.contains("'patch'"), "{err}");
        }
        let bad = task(
            TestActionType::HttpMock,
            vec![("patch", text("response.body.x = ;"))],
        );
        assert!(MockRule::from_task(&bad, "p")
            .unwrap_err()
            .contains("compile"));
    }

    #[test]
    fn a_fixed_reply_gets_status_headers_body_and_a_guessed_content_type() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![
                ("match_path", text("/api/*")),
                ("status", TestParameter::U64(503)),
                ("body", text("{\"error\":\"down\"}")),
            ],
            "down",
        ));
        let r = reply(ask(&mut m, &agent("a"), &request("GET", "/api/x")));
        assert_eq!(r.status, 503);
        assert_eq!(r.body, b"{\"error\":\"down\"}");
        assert!(r
            .headers
            .iter()
            .any(|(n, v)| n == "content-type" && v == "application/json"));
        assert_eq!(r.rule, "down");
        assert_eq!(r.hit, 1);
        assert_eq!(
            ask(&mut m, &agent("a"), &request("GET", "/other")),
            MockDecision::NoMatch
        );
    }

    #[test]
    fn method_is_case_insensitive_and_the_newest_rule_wins() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("body", text("old"))], "a"));
        m.install(rule(
            vec![("match_method", text("post")), ("body", text("new"))],
            "b",
        ));
        let r = reply(ask(&mut m, &agent("a"), &request("POST", "/x")));
        assert_eq!(r.body, b"new");
        let r = reply(ask(&mut m, &agent("a"), &request("GET", "/x")));
        assert_eq!(r.body, b"old");
    }

    #[test]
    fn times_stops_a_rule_and_the_next_one_answers() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("body", text("ok"))], "healthy"));
        m.install(rule(
            vec![
                ("status", TestParameter::U64(500)),
                ("times", TestParameter::U64(2)),
            ],
            "flaky",
        ));
        let a = agent("a");
        let statuses: Vec<u16> = (0..4)
            .map(|_| reply(ask(&mut m, &a, &request("GET", "/"))).status)
            .collect();
        assert_eq!(statuses, vec![500, 500, 200, 200]);
    }

    fn for_machine(mut r: MockRule, machine: &str) -> MockRule {
        r.agent = Some(machine.to_string());
        r
    }

    #[test]
    fn a_machines_rule_answers_that_machine_only() {
        let mut m = RunMocks::default();
        m.install(for_machine(
            rule(vec![("status", TestParameter::U64(503))], "down"),
            "W10-01",
        ));
        assert_eq!(
            reply(ask(&mut m, &agent("w10-01"), &request("GET", "/"))).status,
            503
        );
        assert_eq!(
            ask(&mut m, &agent("W7-02"), &request("GET", "/")),
            MockDecision::NoMatch
        );
    }

    #[test]
    fn two_machines_installing_one_rule_name_do_not_reset_each_other() {
        let mut m = RunMocks::default();
        let counting = || {
            rule(
                vec![("script", text("#{status: 200, body: #{hit: hit}}"))],
                "count",
            )
        };
        m.install(for_machine(counting(), "A"));
        let a = agent("A");
        assert_eq!(
            reply(ask(&mut m, &a, &request("GET", "/"))).body,
            br#"{"hit":1}"#
        );
        assert_eq!(
            reply(ask(&mut m, &a, &request("GET", "/"))).body,
            br#"{"hit":2}"#
        );
        // B installs the same name later: A's counter must survive.
        m.install(for_machine(counting(), "B"));
        assert_eq!(
            reply(ask(&mut m, &a, &request("GET", "/"))).body,
            br#"{"hit":3}"#
        );
        assert_eq!(
            reply(ask(&mut m, &agent("B"), &request("GET", "/"))).body,
            br#"{"hit":1}"#
        );
        assert_eq!(m.rules.len(), 2);
    }

    #[test]
    fn a_machines_clear_removes_only_its_own_rules() {
        let mut m = RunMocks::default();
        m.install(for_machine(rule(vec![("body", text("a"))], "r"), "A"));
        m.install(for_machine(rule(vec![("body", text("b"))], "r"), "B"));
        m.install(rule(vec![("body", text("all"))], "r"));
        m.clear(&["r".to_string()], Some("A"));
        let left: Vec<_> = m.rules.iter().map(MockRule::key).collect();
        assert_eq!(left.len(), 2);
        assert!(left.contains(&"r@B".to_string()) && left.contains(&"r".to_string()));
        // A clear that names no machine removes the name for everyone.
        m.clear(&["r".to_string()], None);
        assert!(m.rules.is_empty() && m.hits.is_empty() && m.state.is_empty());
    }

    #[test]
    fn installing_a_name_again_replaces_it_and_clear_removes() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("body", text("one"))], "r"));
        m.install(rule(vec![("body", text("two"))], "r"));
        m.install(rule(vec![("body", text("keep"))], "k"));
        assert_eq!(m.rules.len(), 2);
        m.clear(&["r".to_string()], None);
        assert_eq!(m.rules.len(), 1);
        assert_eq!(m.rules[0].name, "k");
        m.clear(&[], None);
        assert!(m.rules.is_empty() && m.hits.is_empty());
    }

    #[test]
    fn a_match_script_can_pick_one_node() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![
                ("match", text("agent.hostname == \"W10-01\"")),
                ("status", TestParameter::U64(503)),
            ],
            "only-w10",
        ));
        assert_eq!(
            reply(ask(&mut m, &agent("W10-01"), &request("GET", "/"))).status,
            503
        );
        assert_eq!(
            ask(&mut m, &agent("W7-02"), &request("GET", "/")),
            MockDecision::NoMatch
        );
    }

    #[test]
    fn a_script_builds_the_reply_and_keeps_state_between_hits() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![(
                "script",
                text(
                    r#"
                    if state.contains("n") { state.n += 1; } else { state.n = 1; }
                    if hit <= 2 { #{status: 503, body: #{retry: state.n}} }
                    else { #{status: 200, headers: #{"x-run": run.id}, body: "fine"} }
                    "#,
                ),
            )],
            "seq",
        ));
        let a = agent("a");
        let first = reply(ask(&mut m, &a, &request("GET", "/")));
        assert_eq!(
            (first.status, first.body.as_slice()),
            (503, &b"{\"retry\":1}"[..])
        );
        let second = reply(ask(&mut m, &a, &request("GET", "/")));
        assert_eq!(second.body, b"{\"retry\":2}");
        let third = reply(ask(&mut m, &a, &request("GET", "/")));
        assert_eq!(third.status, 200);
        assert!(third
            .headers
            .iter()
            .any(|(n, v)| n == "x-run" && v == "run-1"));
    }

    #[test]
    fn a_script_error_is_a_failed_decision_not_a_silent_miss() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("script", text("42"))], "bad"));
        match ask(&mut m, &agent("a"), &request("GET", "/")) {
            MockDecision::Failed { rule, message } => {
                assert_eq!(rule, "bad");
                assert!(message.contains("must return a map"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_request_body_is_visible_to_scripts() {
        let mut m = RunMocks::default();
        m.install(rule(
            vec![("script", text("#{status: 200, body: body.name}"))],
            "echo",
        ));
        let mut req = request("POST", "/x");
        req.json = Some(json!({"name": "node-7"}));
        assert_eq!(reply(ask(&mut m, &agent("a"), &req)).body, b"node-7");
    }

    #[test]
    fn body_files_come_from_the_file_store() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("body_file", text("canned.json"))], "f"));
        let a = agent("a");
        let ctx = MockContext {
            agent: &a,
            run_id: "r",
            scene: 0,
            phase: 0,
        };
        let r = reply(decide(&mut m, &request("GET", "/"), &ctx, |n| {
            (n == "canned.json").then(|| b"{}".to_vec())
        }));
        assert_eq!(r.body, b"{}");
        let missing = decide(&mut m, &request("GET", "/"), &ctx, |_| None);
        assert!(matches!(missing, MockDecision::Failed { .. }));
    }

    #[test]
    fn delay_is_carried_to_the_reply() {
        let mut m = RunMocks::default();
        m.install(rule(vec![("delay", text("1500ms"))], "slow"));
        let r = reply(ask(&mut m, &agent("a"), &request("GET", "/")));
        assert_eq!(r.delay, Duration::from_millis(1500));
    }

    #[test]
    fn bad_rules_are_refused_when_declared() {
        let bad = |params: Vec<(&str, TestParameter)>| {
            MockRule::from_task(&task(TestActionType::HttpMock, params), "x").unwrap_err()
        };
        assert!(bad(vec![("status", TestParameter::U64(99))]).contains("100-599"));
        assert!(bad(vec![("script", text("1 +"))]).contains("compile"));
        assert!(bad(vec![("match", text("(("))]).contains("compile"));
        assert!(bad(vec![("body", text("a")), ("body_file", text("b"))]).contains("either"));
        assert!(bad(vec![("delay", TestParameter::Bool(true))]).contains("duration"));
    }

    #[test]
    fn clear_names_accepts_a_name_a_list_or_nothing() {
        let clear =
            |p: Vec<(&str, TestParameter)>| clear_names(&task(TestActionType::HttpMockClear, p));
        assert_eq!(clear(vec![]).unwrap(), Vec::<String>::new());
        assert_eq!(clear(vec![("rules", text("a"))]).unwrap(), vec!["a"]);
        assert_eq!(
            clear(vec![(
                "rules",
                TestParameter::Vec(vec![text("a"), text("b")])
            )])
            .unwrap(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn mock_mode_parses() {
        assert_eq!(MockMode::parse("Stub").unwrap(), MockMode::Stub);
        assert_eq!(MockMode::parse("only").unwrap(), MockMode::Only);
        assert_eq!(MockMode::parse("").unwrap(), MockMode::Off);
        assert!(MockMode::parse("maybe").is_err());
    }
}
