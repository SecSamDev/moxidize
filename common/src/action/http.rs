//! `HttpCall`: one HTTP request made by the agent, with checks on the answer and values saved
//! from it for later phases. Only parsing lives here; the request itself is the agent's.
//!
//! ```yaml
//! actions:
//!   - name: Login
//!     action: HttpCall
//!     parameters:
//!       method: POST
//!       url: "https://${api_host}/auth/token"
//!       form: { grant_type: password, username: "${api_user}", password: "${api_password}" }
//!       expect_status: [200]
//!       capture: { api_token: /access_token }
//!       secret: [api_token]
//! ```

use std::time::Duration;

use serde_json::Value;

use crate::{
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
};

use super::get_string_field;

pub const HTTP_METHOD: &str = "method";
pub const HTTP_URL: &str = "url";
pub const HTTP_HEADERS: &str = "headers";
pub const HTTP_QUERY: &str = "query";
pub const HTTP_JSON: &str = "json";
pub const HTTP_FORM: &str = "form";
pub const HTTP_BODY: &str = "body";
pub const HTTP_CONTENT_TYPE: &str = "content_type";
pub const HTTP_TIMEOUT: &str = "timeout";
pub const HTTP_TLS_CA: &str = "tls_ca";
pub const HTTP_TLS_INSECURE: &str = "tls_insecure";
pub const HTTP_PROXY: &str = "proxy";
pub const HTTP_FOLLOW_REDIRECTS: &str = "follow_redirects";
pub const HTTP_EXPECT_STATUS: &str = "expect_status";
pub const HTTP_EXPECT_JSON: &str = "expect_json";
pub const HTTP_CAPTURE: &str = "capture";
pub const HTTP_SECRET: &str = "secret";
pub const HTTP_RETRY_SAFE: &str = "retry_safe";
pub const HTTP_RETRIES: &str = "retries";
pub const HTTP_RETRY_DELAY: &str = "retry_delay";
pub const HTTP_REUSE_TOKEN: &str = "reuse_token";
pub const HTTP_REUSE_MARGIN: &str = "reuse_margin";
pub const HTTP_SAVE_RESPONSE: &str = "save_response";
pub const HTTP_MAX_BODY: &str = "max_body";
pub const HTTP_POLL: &str = "poll";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_MAX_BODY: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum HttpBody {
    None,
    Json(Value),
    Form(Vec<(String, String)>),
    Raw {
        text: String,
        content_type: Option<String>,
    },
}

/// Which certificate authorities the request trusts besides the built-in web roots.
#[derive(Clone, Debug, PartialEq)]
pub enum TlsCa {
    /// Built-in web roots only.
    Default,
    /// The CA the agent uses to talk to the moxidize server.
    Moxidize,
    /// A PEM file on the agent.
    File(String),
    /// A PEM, base64 encoded (so it can travel in a variable).
    Base64(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ProxyMode {
    /// Honour `HTTPS_PROXY`/`NO_PROXY` of the agent's environment.
    Env,
    /// Connect directly.
    None,
    Url(String),
}

/// An accepted status: an exact code or a class (`2xx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusMatch {
    Exact(u16),
    Class(u16),
}

impl StatusMatch {
    pub fn matches(&self, status: u16) -> bool {
        match *self {
            StatusMatch::Exact(c) => c == status,
            StatusMatch::Class(c) => status / 100 == c,
        }
    }
}

/// A test on one value of a JSON document, written in the scenario instead of a script.
///
/// `"text"`, a number or a boolean means equal; a list means equal to any of them; a map holds
/// one operator: `eq`, `ne`, `in`, `gt`, `ge`, `lt`, `le`, `exists`, `contains`.
#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Eq(Value),
    Ne(Value),
    In(Vec<Value>),
    Gt(f64),
    Ge(f64),
    Lt(f64),
    Le(f64),
    Exists(bool),
    /// A text containing the text, or a list containing the value.
    Contains(Value),
    /// Text equal to this one, ignoring letter case.
    EqCi(String),
    /// Text containing this one, ignoring letter case.
    ContainsCi(String),
}

/// Same value, ignoring whether a scalar was written as text (`"42"` equals `42`, `"true"`
/// equals `true`): values from variables are always text.
fn same(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    };
    match (text(a), text(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl Condition {
    pub fn holds(&self, got: Option<&Value>) -> bool {
        let present = got.is_some_and(|v| !v.is_null());
        match self {
            Condition::Exists(want) => present == *want,
            _ if !present => matches!(self, Condition::Ne(_)),
            Condition::Eq(w) => same(got.unwrap(), w),
            Condition::Ne(w) => !same(got.unwrap(), w),
            Condition::In(ws) => ws.iter().any(|w| same(got.unwrap(), w)),
            Condition::Gt(n) => number(got.unwrap()).is_some_and(|v| v > *n),
            Condition::Ge(n) => number(got.unwrap()).is_some_and(|v| v >= *n),
            Condition::Lt(n) => number(got.unwrap()).is_some_and(|v| v < *n),
            Condition::Le(n) => number(got.unwrap()).is_some_and(|v| v <= *n),
            Condition::EqCi(w) => {
                text_of(got.unwrap()).is_some_and(|t| t.to_lowercase() == w.to_lowercase())
            }
            Condition::ContainsCi(w) => {
                text_of(got.unwrap()).is_some_and(|t| t.to_lowercase().contains(&w.to_lowercase()))
            }
            Condition::Contains(w) => match got.unwrap() {
                Value::String(s) => match w {
                    Value::String(x) => s.contains(x.as_str()),
                    other => s.contains(&other.to_string()),
                },
                Value::Array(items) => items.iter().any(|i| same(i, w)),
                _ => false,
            },
        }
    }

    fn parse(p: &TestParameter) -> Result<Condition, String> {
        match p {
            TestParameter::Vec(v) => Ok(Condition::In(v.iter().map(to_json).collect())),
            TestParameter::Obj(m) => {
                let mut it = m.iter();
                let (Some((op, arg)), None) = (it.next(), it.next()) else {
                    return Err("a condition map holds exactly one operator".into());
                };
                let num = || number(&to_json(arg)).ok_or_else(|| format!("`{op}` needs a number"));
                match op.as_str() {
                    "eq" => Ok(Condition::Eq(to_json(arg))),
                    "ne" => Ok(Condition::Ne(to_json(arg))),
                    "in" => match arg {
                        TestParameter::Vec(v) => Ok(Condition::In(v.iter().map(to_json).collect())),
                        _ => Err("`in` needs a list".into()),
                    },
                    "gt" => Ok(Condition::Gt(num()?)),
                    "ge" => Ok(Condition::Ge(num()?)),
                    "lt" => Ok(Condition::Lt(num()?)),
                    "le" => Ok(Condition::Le(num()?)),
                    "exists" => match arg {
                        TestParameter::Bool(b) => Ok(Condition::Exists(*b)),
                        _ => Err("`exists` needs true or false".into()),
                    },
                    "contains" => Ok(Condition::Contains(to_json(arg))),
                    "eq_ci" | "contains_ci" => {
                        let text = param_text(arg)
                            .ok_or_else(|| format!("`{op}` needs a text"))?;
                        Ok(if op == "eq_ci" {
                            Condition::EqCi(text)
                        } else {
                            Condition::ContainsCi(text)
                        })
                    }
                    other => Err(format!(
                        "unknown operator `{other}` (eq, ne, in, gt, ge, lt, le, exists, contains, eq_ci, contains_ci)"
                    )),
                }
            }
            TestParameter::Null => Err("a condition cannot be empty".into()),
            scalar => Ok(Condition::Eq(to_json(scalar))),
        }
    }
}

/// `{/json/pointer: condition}`; every condition must hold.
pub type Conditions = Vec<(String, Condition)>;

pub fn conditions_hold(conds: &Conditions, doc: &Value) -> bool {
    conds.iter().all(|(ptr, c)| c.holds(doc.pointer(ptr)))
}

fn parse_conditions(p: &TestParameter, what: &str) -> Result<Conditions, String> {
    let TestParameter::Obj(m) = p else {
        return Err(format!(
            "`{what}` must be a map of JSON pointer -> condition"
        ));
    };
    m.iter()
        .map(|(k, v)| {
            if !(k.is_empty() || k.starts_with('/')) {
                return Err(format!(
                    "`{what}` key `{k}` is not a JSON pointer (starts with /)"
                ));
            }
            Condition::parse(v)
                .map(|c| (k.clone(), c))
                .map_err(|e| format!("`{what}.{k}`: {e}"))
        })
        .collect()
}

/// Repeat the request until the answer is what the scenario waits for.
///
/// ```yaml
/// poll:
///   interval: 5s
///   timeout: 2m
///   items: /collection               # where the list is; omit to test the answer itself
///   match:                           # done when some item satisfies all of these
///     /state: [open, inreview]
///     /rule/id: "${rule_id}"
///   fail_if: { /error: { exists: true } }   # stop at once if some item satisfies this
///   capture: { alert_id: /id }       # from the matching item
/// ```
#[derive(Clone, Debug)]
pub struct PollSpec {
    pub interval: Duration,
    pub timeout: Duration,
    pub items: Option<String>,
    pub matcher: Conditions,
    pub fail_if: Conditions,
    /// Variable name -> JSON pointer into the matching item.
    pub capture: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct HttpCallSpec {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    pub body: HttpBody,
    pub timeout: Duration,
    pub tls_ca: TlsCa,
    pub tls_insecure: bool,
    pub proxy: ProxyMode,
    pub follow_redirects: bool,
    pub expect_status: Vec<StatusMatch>,
    /// JSON pointer -> condition the response body must satisfy there.
    pub expect_json: Conditions,
    /// Variable name → JSON pointer into the response body.
    pub capture: Vec<(String, String)>,
    /// Captured names whose values must never be printed or archived.
    pub secret: Vec<String>,
    /// May the request be sent again after a failure or an agent restart?
    pub retry_safe: bool,
    /// Extra attempts after a failure (connection errors always; 5xx/429 only if `retry_safe`).
    pub retries: u32,
    pub retry_delay: Duration,
    /// Skip the request when this variable holds a JWT that stays valid for `reuse_margin`.
    pub reuse_token: Option<String>,
    pub reuse_margin: Duration,
    /// Upload the response body under this name (the bundle's `uploads/`).
    pub save_response: Option<String>,
    pub max_body: usize,
    pub poll: Option<PollSpec>,
}

impl TryFrom<&TestParameters> for HttpCallSpec {
    type Error = MoxidizeError;

    fn try_from(params: &TestParameters) -> MoxidizeResult<Self> {
        let invalid = |m: String| MoxidizeError::InvalidInput(format!("HttpCall: {m}"));
        let url =
            get_string_field(params, HTTP_URL).map_err(|_| invalid("`url` is required".into()))?;
        let method = opt_text(params, HTTP_METHOD)
            .unwrap_or_else(|| "GET".into())
            .to_ascii_uppercase();
        if !method.chars().all(|c| c.is_ascii_alphabetic()) || method.is_empty() {
            return Err(invalid(format!("invalid method `{method}`")));
        }
        let headers = pairs(params, HTTP_HEADERS).map_err(invalid)?;
        let query = pairs(params, HTTP_QUERY).map_err(invalid)?;

        let bodies = [HTTP_JSON, HTTP_FORM, HTTP_BODY]
            .iter()
            .filter(|k| params.contains_key(k))
            .count();
        if bodies > 1 {
            return Err(invalid("use only one of `json`, `form` and `body`".into()));
        }
        let body = if let Some(j) = params.get(HTTP_JSON) {
            // A text value is a JSON document written as a string (so a number can come from a
            // variable); anything else is the structure itself.
            match j {
                TestParameter::Text(t) => HttpBody::Json(
                    serde_json::from_str(t)
                        .map_err(|e| invalid(format!("`json` is not JSON: {e}")))?,
                ),
                other => HttpBody::Json(to_json(other)),
            }
        } else if params.contains_key(HTTP_FORM) {
            HttpBody::Form(pairs(params, HTTP_FORM).map_err(invalid)?)
        } else if let Some(t) = opt_text(params, HTTP_BODY) {
            HttpBody::Raw {
                text: t,
                content_type: opt_text(params, HTTP_CONTENT_TYPE),
            }
        } else {
            HttpBody::None
        };

        let timeout = params
            .get(HTTP_TIMEOUT)
            .and_then(|p| Duration::try_from(p).ok())
            .unwrap_or(DEFAULT_TIMEOUT);

        let tls_ca = match opt_text(params, HTTP_TLS_CA).as_deref() {
            None | Some("") | Some("default") => TlsCa::Default,
            Some("moxidize") => TlsCa::Moxidize,
            Some(v) => match v.strip_prefix("b64:") {
                Some(b) => TlsCa::Base64(b.trim().to_string()),
                None => TlsCa::File(v.to_string()),
            },
        };
        let proxy = match opt_text(params, HTTP_PROXY).as_deref() {
            None | Some("") | Some("env") => ProxyMode::Env,
            Some("none") => ProxyMode::None,
            Some(u) => ProxyMode::Url(u.to_string()),
        };

        let expect_status = match params.get(HTTP_EXPECT_STATUS) {
            None => vec![StatusMatch::Class(2)],
            Some(TestParameter::Vec(v)) => v
                .iter()
                .map(|s| status_match(s).map_err(&invalid))
                .collect::<Result<_, _>>()?,
            Some(one) => vec![status_match(one).map_err(&invalid)?],
        };

        let expect_json = match params.get(HTTP_EXPECT_JSON) {
            None => Vec::new(),
            Some(p) => parse_conditions(p, "expect_json").map_err(invalid)?,
        };
        let poll = match params.get(HTTP_POLL) {
            None => None,
            Some(p) => Some(parse_poll(p).map_err(invalid)?),
        };

        let capture = match params.get(HTTP_CAPTURE) {
            None => Vec::new(),
            Some(TestParameter::Obj(m)) => {
                let mut out = Vec::new();
                for (name, ptr) in m {
                    let ptr = param_text(ptr).ok_or_else(|| {
                        invalid(format!("`capture.{name}` must be a JSON pointer"))
                    })?;
                    if !(ptr.is_empty() || ptr.starts_with('/')) {
                        return Err(invalid(format!(
                            "`capture.{name}` is not a JSON pointer (starts with /): `{ptr}`"
                        )));
                    }
                    if name.is_empty()
                        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    {
                        return Err(invalid(format!(
                            "capture name `{name}` may only hold letters, digits and _"
                        )));
                    }
                    out.push((name.clone(), ptr));
                }
                out
            }
            Some(_) => {
                return Err(invalid(
                    "`capture` must be a map of name → JSON pointer".into(),
                ))
            }
        };

        let secret: Vec<String> = match params.get(HTTP_SECRET) {
            None => Vec::new(),
            Some(TestParameter::Vec(v)) => v.iter().filter_map(param_text).collect(),
            Some(one) => param_text(one).into_iter().collect(),
        };
        for s in &secret {
            let polled = poll.iter().any(|p| p.capture.iter().any(|(n, _)| n == s));
            if !capture.iter().any(|(n, _)| n == s) && !polled {
                return Err(invalid(format!(
                    "`secret` names `{s}`, which is not captured"
                )));
            }
        }

        let retry_safe = match params.get(HTTP_RETRY_SAFE) {
            Some(TestParameter::Bool(b)) => *b,
            Some(TestParameter::Text(t)) => t.eq_ignore_ascii_case("true"),
            _ => matches!(
                method.as_str(),
                "GET" | "HEAD" | "PUT" | "DELETE" | "OPTIONS"
            ),
        };
        let retries = params
            .get(HTTP_RETRIES)
            .and_then(|p| u64::try_from(p).ok())
            .unwrap_or(0)
            .min(10) as u32;
        let retry_delay = params
            .get(HTTP_RETRY_DELAY)
            .and_then(|p| Duration::try_from(p).ok())
            .unwrap_or(Duration::from_secs(2));

        let follow_redirects = !matches!(
            params.get(HTTP_FOLLOW_REDIRECTS),
            Some(TestParameter::Bool(false))
        );
        let tls_insecure = matches!(
            params.get(HTTP_TLS_INSECURE),
            Some(TestParameter::Bool(true))
        );
        let reuse_token = opt_text(params, HTTP_REUSE_TOKEN).filter(|s| !s.is_empty());
        let reuse_margin = params
            .get(HTTP_REUSE_MARGIN)
            .and_then(|p| Duration::try_from(p).ok())
            .unwrap_or(Duration::from_secs(60));
        let save_response = opt_text(params, HTTP_SAVE_RESPONSE).filter(|s| !s.is_empty());
        if let Some(n) = &save_response {
            if n.contains('/') || n.contains('\\') || n.contains("..") {
                return Err(invalid("`save_response` must be a plain file name".into()));
            }
        }
        let max_body = params
            .get(HTTP_MAX_BODY)
            .and_then(|p| u64::try_from(p).ok())
            .map(|v| v as usize)
            .unwrap_or(DEFAULT_MAX_BODY);

        Ok(HttpCallSpec {
            method,
            url,
            headers,
            query,
            body,
            timeout,
            tls_ca,
            tls_insecure,
            proxy,
            follow_redirects,
            expect_status,
            expect_json,
            capture,
            secret,
            retry_safe,
            retries,
            retry_delay,
            reuse_token,
            reuse_margin,
            save_response,
            max_body,
            poll,
        })
    }
}

/// A scalar parameter as text (numbers and booleans too); `None` for maps, lists and null.
pub fn param_text(p: &TestParameter) -> Option<String> {
    match p {
        TestParameter::Text(t) => Some(t.clone()),
        TestParameter::Bool(b) => Some(b.to_string()),
        TestParameter::U64(n) => Some(n.to_string()),
        TestParameter::I64(n) => Some(n.to_string()),
        TestParameter::F64(n) => Some(n.to_string()),
        _ => None,
    }
}

fn opt_text(params: &TestParameters, key: &str) -> Option<String> {
    params.get(key).and_then(param_text)
}

/// A map `{name: value}` or a list of `[name, value]` pairs (which allows repeated names).
fn pairs(params: &TestParameters, key: &str) -> Result<Vec<(String, String)>, String> {
    match params.get(key) {
        None | Some(TestParameter::Null) => Ok(Vec::new()),
        Some(TestParameter::Obj(m)) => m
            .iter()
            .map(|(k, v)| {
                param_text(v)
                    .map(|v| (k.clone(), v))
                    .ok_or_else(|| format!("`{key}.{k}` must be a text, number or boolean"))
            })
            .collect(),
        Some(TestParameter::Vec(items)) => items
            .iter()
            .map(|item| match item {
                TestParameter::Vec(pair) if pair.len() == 2 => {
                    match (param_text(&pair[0]), param_text(&pair[1])) {
                        (Some(k), Some(v)) => Ok((k, v)),
                        _ => Err(format!("`{key}` pairs must be [name, value] scalars")),
                    }
                }
                _ => Err(format!("`{key}` list entries must be [name, value] pairs")),
            })
            .collect(),
        Some(_) => Err(format!(
            "`{key}` must be a map or a list of [name, value] pairs"
        )),
    }
}

fn status_match(p: &TestParameter) -> Result<StatusMatch, String> {
    let text = param_text(p).ok_or("`expect_status` entries must be codes or classes like 2xx")?;
    let t = text.trim().to_ascii_lowercase();
    if let Some(class) = t.strip_suffix("xx") {
        return match class.parse::<u16>() {
            Ok(c) if (1..=5).contains(&c) => Ok(StatusMatch::Class(c)),
            _ => Err(format!("invalid status class `{text}`")),
        };
    }
    match t.parse::<u16>() {
        Ok(c) if (100..=599).contains(&c) => Ok(StatusMatch::Exact(c)),
        _ => Err(format!("invalid status `{text}`")),
    }
}

fn parse_capture_map(p: &TestParameter, what: &str) -> Result<Vec<(String, String)>, String> {
    let TestParameter::Obj(m) = p else {
        return Err(format!("`{what}` must be a map of name -> JSON pointer"));
    };
    let mut out = Vec::new();
    for (name, ptr) in m {
        let ptr =
            param_text(ptr).ok_or_else(|| format!("`{what}.{name}` must be a JSON pointer"))?;
        if !(ptr.is_empty() || ptr.starts_with('/')) {
            return Err(format!(
                "`{what}.{name}` is not a JSON pointer (starts with /): `{ptr}`"
            ));
        }
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(format!(
                "capture name `{name}` may only hold letters, digits and _"
            ));
        }
        out.push((name.clone(), ptr));
    }
    Ok(out)
}

fn parse_poll(p: &TestParameter) -> Result<PollSpec, String> {
    let TestParameter::Obj(m) = p else {
        return Err("`poll` must be a map".into());
    };
    for k in m.keys() {
        if ![
            "interval", "timeout", "items", "match", "fail_if", "capture",
        ]
        .contains(&k.as_str())
        {
            return Err(format!(
                "unknown `poll` key `{k}` (interval, timeout, items, match, fail_if, capture)"
            ));
        }
    }
    let duration = |key: &str, default: u64| -> Result<Duration, String> {
        match m.get(key) {
            None => Ok(Duration::from_secs(default)),
            Some(v) => Duration::try_from(v).map_err(|_| format!("`poll.{key}` is not a duration")),
        }
    };
    let interval = duration("interval", 5)?;
    if interval < Duration::from_millis(10) {
        return Err("`poll.interval` is too short".into());
    }
    let items = match m.get("items") {
        None => None,
        Some(v) => {
            let ptr = param_text(v).ok_or("`poll.items` must be a JSON pointer")?;
            if !(ptr.is_empty() || ptr.starts_with('/')) {
                return Err("`poll.items` must be a JSON pointer (starts with /)".into());
            }
            Some(ptr)
        }
    };
    let matcher = match m.get("match") {
        Some(v) => parse_conditions(v, "poll.match")?,
        None => Vec::new(),
    };
    if matcher.is_empty() {
        return Err("`poll.match` is required: what to wait for".into());
    }
    let fail_if = match m.get("fail_if") {
        Some(v) => parse_conditions(v, "poll.fail_if")?,
        None => Vec::new(),
    };
    let capture = match m.get("capture") {
        Some(v) => parse_capture_map(v, "poll.capture")?,
        None => Vec::new(),
    };
    Ok(PollSpec {
        interval,
        timeout: duration("timeout", 60)?,
        items,
        matcher,
        fail_if,
        capture,
    })
}

pub fn to_json(p: &TestParameter) -> Value {
    match p {
        TestParameter::Text(t) => Value::String(t.clone()),
        TestParameter::Bool(b) => Value::Bool(*b),
        TestParameter::U64(n) => Value::from(*n),
        TestParameter::I64(n) => Value::from(*n),
        TestParameter::F64(n) => serde_json::Number::from_f64(*n)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        TestParameter::Obj(m) => {
            Value::Object(m.iter().map(|(k, v)| (k.clone(), to_json(v))).collect())
        }
        TestParameter::Vec(v) => Value::Array(v.iter().map(to_json).collect()),
        TestParameter::Null => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(yaml: &str) -> TestParameters {
        let sp: crate::parameters::ScenarioParameters = serde_yaml::from_str(yaml).unwrap();
        (&sp).into()
    }

    #[test]
    fn minimal_call_defaults() {
        let s = HttpCallSpec::try_from(&params("url: https://h/x")).unwrap();
        assert_eq!(s.method, "GET");
        assert_eq!(s.expect_status, vec![StatusMatch::Class(2)]);
        assert!(s.retry_safe);
        assert_eq!(s.body, HttpBody::None);
    }

    #[test]
    fn post_is_not_retry_safe_unless_asked() {
        let s = HttpCallSpec::try_from(&params("url: https://h/x\nmethod: post")).unwrap();
        assert_eq!(s.method, "POST");
        assert!(!s.retry_safe);
        let s = HttpCallSpec::try_from(&params("url: https://h/x\nmethod: POST\nretry_safe: true"))
            .unwrap();
        assert!(s.retry_safe);
    }

    #[test]
    fn form_capture_and_secret() {
        let s = HttpCallSpec::try_from(&params(
            "url: https://h/t\nmethod: POST\nform: {a: '1', b: x}\nexpect_status: [200, 4xx]\ncapture: {tok: /access_token}\nsecret: [tok]",
        ))
        .unwrap();
        assert_eq!(
            s.body,
            HttpBody::Form(vec![("a".into(), "1".into()), ("b".into(), "x".into())])
        );
        assert_eq!(
            s.expect_status,
            vec![StatusMatch::Exact(200), StatusMatch::Class(4)]
        );
        assert_eq!(
            s.capture,
            vec![("tok".to_string(), "/access_token".to_string())]
        );
        assert_eq!(s.secret, vec!["tok".to_string()]);
    }

    #[test]
    fn json_text_body_is_parsed() {
        let s = HttpCallSpec::try_from(&params("url: https://h\nmethod: POST\njson: '{\"n\": 5}'"))
            .unwrap();
        assert_eq!(s.body, HttpBody::Json(serde_json::json!({"n": 5})));
    }

    #[test]
    fn rejects_bad_input() {
        for yaml in [
            "method: GET",
            "url: https://h\njson: {a: 1}\nform: {a: 1}",
            "url: https://h\ncapture: {x: not_a_pointer}",
            "url: https://h\nsecret: [nope]",
            "url: https://h\nexpect_status: [99]",
            "url: https://h\nsave_response: ../x",
        ] {
            assert!(HttpCallSpec::try_from(&params(yaml)).is_err(), "{yaml}");
        }
    }

    #[test]
    fn conditions_compare_loosely_and_support_operators() {
        let doc = serde_json::json!({"n": 3, "id": "42", "state": "open", "tags": ["a", "b"], "gone": null});
        let hold = |yaml: &str| {
            let p = params(&format!("url: x\nexpect_json: {yaml}"));
            let spec = HttpCallSpec::try_from(&p).unwrap();
            conditions_hold(&spec.expect_json, &doc)
        };
        assert!(hold("{/id: 42}"), "number written for a text value");
        assert!(hold("{/n: '3'}"));
        assert!(hold("{/state: [open, inreview]}"));
        assert!(!hold("{/state: [closed]}"));
        assert!(hold("{/n: {gt: 2}}") && !hold("{/n: {gt: 3}}") && hold("{/n: {ge: 3}}"));
        assert!(hold("{/gone: {exists: false}}") && hold("{/missing: {exists: false}}"));
        assert!(hold("{/tags: {contains: b}}") && hold("{/state: {contains: pe}}"));
        assert!(hold("{/state: {ne: closed}}") && hold("{/missing: {ne: x}}"));
        assert!(!hold("{/missing: x}"));
        assert!(hold("{/state: {eq_ci: OPEN}}") && !hold("{/state: {eq_ci: ope}}"));
        assert!(hold("{/state: {contains_ci: PE}}") && !hold("{/missing: {eq_ci: x}}"));
    }

    #[test]
    fn poll_is_parsed_and_validated() {
        let s = HttpCallSpec::try_from(&params(
            "url: x\npoll: {interval: 2s, timeout: 1m, items: /collection, match: {/state: [open]}, fail_if: {/error: {exists: true}}, capture: {alert_id: /id}}\nsecret: [alert_id]",
        ))
        .unwrap();
        let p = s.poll.unwrap();
        assert_eq!(p.interval, Duration::from_secs(2));
        assert_eq!(p.timeout, Duration::from_secs(60));
        assert_eq!(p.items.as_deref(), Some("/collection"));
        assert_eq!(p.capture, vec![("alert_id".to_string(), "/id".to_string())]);
        for bad in [
            "url: x\npoll: {interval: 1s}",
            "url: x\npoll: {match: {/a: 1}, nope: 1}",
            "url: x\npoll: {match: {/a: {zz: 1}}}",
            "url: x\npoll: {match: {a: 1}}",
            "url: x\npoll: {match: {/a: 1}, interval: 1ms}",
        ] {
            assert!(HttpCallSpec::try_from(&params(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn repeated_query_names_use_the_pair_list() {
        let s = HttpCallSpec::try_from(&params("url: https://h\nquery: [[id, '1'], [id, '2']]"))
            .unwrap();
        assert_eq!(s.query.len(), 2);
    }
}
