//! `HttpCall`: one HTTP request from the agent (see `moxidize_core::action::http`).
//!
//! Retries are owned by this action: the agent loop's generic retry would re-run the whole
//! task, POST included, so [`crate::state::AgentState::set_no_retry`] turns it off for
//! `HttpCall` and errors returned from here are final.

mod client;
mod jwt;
#[cfg(test)]
mod tests;

use std::{collections::BTreeMap, io::Read, sync::mpsc::SyncSender, time::Duration};

use moxidize_core::{
    action::http::{conditions_hold, HttpBody, HttpCallSpec},
    err::{MoxidizeError, MoxidizeResult},
    parameters::{TestParameter, TestParameters},
    tasks::TaskOutput,
    variables::TestVariables,
};
use serde_json::Value;

use crate::common::{CancellationToken, StateEffect};

pub use jwt::{base64_decode, jwt_expiry_secs};

/// Longest slice of an unexpected answer quoted in an error.
const ERROR_EXCERPT: usize = 300;

pub fn http_call(
    params: &TestParameters,
    vars: &TestVariables,
    effects: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let spec = HttpCallSpec::try_from(params)?;
    ensure_resolved(&spec)?;

    if let Some(name) = &spec.reuse_token {
        if token_still_valid(vars, name, spec.reuse_margin) {
            log::info!("HttpCall skipped: `{name}` still holds a valid token");
            return Ok(());
        }
    }

    let client = client::client_for(&spec)?;
    let shown_url = client::loggable_url(&spec.url);
    if spec.poll.is_some() {
        return poll(&client, &spec, &shown_url, effects, token);
    }
    let attempts = spec.retries + 1;
    let mut last_err = None;

    for attempt in 1..=attempts {
        if token.is_cancelled() {
            return Err(MoxidizeError::Other("HttpCall cancelled".into()));
        }
        let started = std::time::Instant::now();
        match send_once(&client, &spec, token) {
            Ok(answer) => {
                log::info!(
                    "HttpCall {} {} -> {} ({} ms)",
                    spec.method,
                    shown_url,
                    answer.status,
                    started.elapsed().as_millis()
                );
                let status_ok = spec.expect_status.iter().any(|m| m.matches(answer.status));
                let retryable_status =
                    !status_ok && (answer.status >= 500 || answer.status == 429) && spec.retry_safe;
                if retryable_status && attempt < attempts {
                    last_err = Some(status_error(&spec, &answer));
                    sleep_unless_cancelled(spec.retry_delay, token);
                    continue;
                }
                return finish(&spec, &answer, effects);
            }
            Err(CallError { retryable, error }) => {
                log::warn!(
                    "HttpCall {} {} failed (attempt {attempt}/{attempts}): {error}",
                    spec.method,
                    shown_url
                );
                let can_retry = retryable || spec.retry_safe;
                last_err = Some(error);
                if can_retry && attempt < attempts {
                    sleep_unless_cancelled(spec.retry_delay, token);
                    continue;
                }
                break;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| MoxidizeError::Other("HttpCall failed".into())))
}

/// Repeats the request until some item (or the answer itself) satisfies `poll.match`. A bad
/// status or a failed request is just "not yet": polling goes on until the deadline, and the
/// last such problem is reported if it never worked.
fn poll(
    client: &reqwest::blocking::Client,
    spec: &HttpCallSpec,
    shown_url: &str,
    effects: &SyncSender<StateEffect>,
    token: &CancellationToken,
) -> MoxidizeResult<()> {
    let p = spec.poll.as_ref().expect("checked by the caller");
    let deadline = std::time::Instant::now() + p.timeout;
    let mut round = 0u32;
    let mut last = String::from("no answer yet");
    loop {
        round += 1;
        if token.is_cancelled() {
            return Err(MoxidizeError::Other("HttpCall cancelled".into()));
        }
        match send_once(client, spec, token) {
            Err(e) => last = e.error.to_string(),
            Ok(answer) if !spec.expect_status.iter().any(|m| m.matches(answer.status)) => {
                last = status_error(spec, &answer).to_string();
            }
            Ok(answer) => {
                let json: Option<Value> = serde_json::from_slice(&answer.body).ok();
                match &json {
                    None => last = "the answer is not JSON".into(),
                    Some(doc) => {
                        let items: Vec<&Value> = match &p.items {
                            None => vec![doc],
                            Some(ptr) => match doc.pointer(ptr) {
                                Some(Value::Array(a)) => a.iter().collect(),
                                Some(_) => {
                                    last = format!("`{ptr}` is not a list in the answer");
                                    Vec::new()
                                }
                                None => {
                                    last = format!("nothing at `{ptr}` in the answer");
                                    Vec::new()
                                }
                            },
                        };
                        if !p.fail_if.is_empty()
                            && items.iter().any(|i| conditions_hold(&p.fail_if, i))
                        {
                            return Err(MoxidizeError::Other(format!(
                                "HttpCall: poll stopped, an item satisfies fail_if (round {round})"
                            )));
                        }
                        if let Some(hit) = items.iter().find(|i| conditions_hold(&p.matcher, i)) {
                            log::info!(
                                "HttpCall {} {} matched after {} round(s)",
                                spec.method,
                                shown_url,
                                round
                            );
                            return finish_poll(spec, p, hit, &answer, effects);
                        }
                        last = format!("{} item(s), none matches yet", items.len());
                    }
                }
            }
        }
        if std::time::Instant::now() + p.interval > deadline {
            return Err(MoxidizeError::Other(format!(
                "HttpCall: {} {} did not match within {:?} ({round} round(s)); last: {last}",
                spec.method, shown_url, p.timeout
            )));
        }
        log::debug!("HttpCall poll round {round}: {last}");
        sleep_unless_cancelled(p.interval, token);
    }
}

/// Values from the matching item (`poll.capture`), then the usual checks on the answer.
fn finish_poll(
    spec: &HttpCallSpec,
    p: &moxidize_core::action::http::PollSpec,
    item: &Value,
    answer: &Answer,
    effects: &SyncSender<StateEffect>,
) -> MoxidizeResult<()> {
    let mut outputs = BTreeMap::new();
    let mut problems = Vec::new();
    for (name, pointer) in &p.capture {
        match item.pointer(pointer).filter(|v| !v.is_null()) {
            Some(v) => {
                outputs.insert(
                    name.clone(),
                    TaskOutput {
                        value: value_text(v),
                        secret: spec.secret.contains(name),
                    },
                );
            }
            None => problems.push(format!(
                "poll.capture `{name}`: nothing at `{pointer}` in the matching item"
            )),
        }
    }
    if !outputs.is_empty() {
        let names: Vec<&String> = outputs.keys().collect();
        log::info!("HttpCall saved: {names:?}");
        let _ = effects.send(StateEffect::RecordOutputs(outputs));
    }
    if !problems.is_empty() {
        return Err(MoxidizeError::Other(format!(
            "HttpCall: {}",
            problems.join("; ")
        )));
    }
    finish(spec, answer, effects)
}

struct Answer {
    status: u16,
    body: Vec<u8>,
}

struct CallError {
    /// Nothing reached the server (connection failed), so sending again is always safe.
    retryable: bool,
    error: MoxidizeError,
}

fn send_once(
    client: &reqwest::blocking::Client,
    spec: &HttpCallSpec,
    token: &CancellationToken,
) -> Result<Answer, CallError> {
    let fatal = |e: String| CallError {
        retryable: false,
        error: MoxidizeError::Other(format!("HttpCall: {e}")),
    };
    let method = reqwest::Method::from_bytes(spec.method.as_bytes())
        .map_err(|e| fatal(format!("invalid method: {e}")))?;
    let mut req = client.request(method, &spec.url).timeout(spec.timeout);
    if !spec.query.is_empty() {
        req = req.query(&spec.query);
    }
    for (k, v) in &spec.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req = match &spec.body {
        HttpBody::None => req,
        HttpBody::Json(v) => req.json(v),
        HttpBody::Form(f) => req.form(f),
        HttpBody::Raw { text, content_type } => {
            let has_ct = spec
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
            let req = match content_type {
                Some(ct) if !has_ct => req.header("content-type", ct.as_str()),
                _ => req,
            };
            req.body(text.clone())
        }
    };
    if token.is_cancelled() {
        return Err(fatal("cancelled".into()));
    }
    let resp = req.send().map_err(|e| CallError {
        retryable: e.is_connect(),
        // The error text may quote the URL, query string included: drop it.
        error: MoxidizeError::Other(format!("HttpCall: request failed: {}", e.without_url())),
    })?;
    let status = resp.status().as_u16();
    let mut body = Vec::new();
    resp.take(spec.max_body as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| CallError {
            retryable: false,
            error: MoxidizeError::Other(format!("HttpCall: reading the answer failed: {e}")),
        })?;
    if body.len() > spec.max_body {
        return Err(fatal(format!(
            "the answer is larger than max_body ({} bytes)",
            spec.max_body
        )));
    }
    Ok(Answer { status, body })
}

/// Checks the answer, saves values from it and the answer itself. Values found are sent even
/// when a later check fails, so cleanup phases can still use an id the call created.
fn finish(
    spec: &HttpCallSpec,
    answer: &Answer,
    effects: &SyncSender<StateEffect>,
) -> MoxidizeResult<()> {
    if let Some(name) = &spec.save_response {
        if let Err(e) = save_response(name, &answer.body) {
            log::warn!("HttpCall: cannot save the answer as {name}: {e}");
        }
    }
    if !spec.expect_status.iter().any(|m| m.matches(answer.status)) {
        return Err(status_error(spec, answer));
    }

    let json: Option<Value> = serde_json::from_slice(&answer.body).ok();
    let mut problems = Vec::new();

    let mut outputs = BTreeMap::new();
    for (name, pointer) in &spec.capture {
        match json.as_ref().and_then(|j| j.pointer(pointer)) {
            Some(v) if !v.is_null() => {
                outputs.insert(
                    name.clone(),
                    TaskOutput {
                        value: value_text(v),
                        secret: spec.secret.contains(name),
                    },
                );
            }
            _ => problems.push(format!(
                "capture `{name}`: nothing at `{pointer}` in the answer"
            )),
        }
    }
    if !outputs.is_empty() {
        let names: Vec<&String> = outputs.keys().collect();
        log::info!("HttpCall saved: {names:?}");
        let _ = effects.send(StateEffect::RecordOutputs(outputs));
    }

    for (pointer, condition) in &spec.expect_json {
        let got = json.as_ref().and_then(|j| j.pointer(pointer));
        if !condition.holds(got) {
            problems.push(match got {
                Some(_) => {
                    format!("expect_json `{pointer}`: the value does not satisfy {condition:?}")
                }
                None => format!("expect_json `{pointer}`: not present in the answer"),
            });
        }
    }

    if problems.is_empty() {
        Ok(())
    } else {
        Err(MoxidizeError::Other(format!(
            "HttpCall: {}",
            problems.join("; ")
        )))
    }
}

fn status_error(spec: &HttpCallSpec, answer: &Answer) -> MoxidizeError {
    let text = String::from_utf8_lossy(&answer.body);
    let excerpt: String = text.chars().take(ERROR_EXCERPT).collect();
    MoxidizeError::Other(format!(
        "HttpCall: {} {} answered {}, expected {:?}: {}",
        spec.method,
        client::loggable_url(&spec.url),
        answer.status,
        spec.expect_status,
        excerpt.trim()
    ))
}

/// A saved value is always text: strings as they are, everything else as compact JSON.
fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn save_response(name: &str, body: &[u8]) -> MoxidizeResult<()> {
    let path = crate::common::create_file_in_temp(name);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(&path, body)
        .map_err(|e| MoxidizeError::Other(format!("cannot write the file: {e}")))?;
    let uploaded = crate::api::upload_file(name, path.clone());
    let _ = std::fs::remove_file(&path);
    uploaded
}

/// A `${name}` left after expansion is a variable nothing defined (or captured yet).
fn ensure_resolved(spec: &HttpCallSpec) -> MoxidizeResult<()> {
    let mut texts: Vec<&str> = vec![&spec.url];
    texts.extend(
        spec.headers
            .iter()
            .flat_map(|(k, v)| [k.as_str(), v.as_str()]),
    );
    texts.extend(
        spec.query
            .iter()
            .flat_map(|(k, v)| [k.as_str(), v.as_str()]),
    );
    let json_text;
    match &spec.body {
        HttpBody::None => {}
        HttpBody::Json(v) => {
            json_text = v.to_string();
            texts.push(&json_text);
        }
        HttpBody::Form(f) => texts.extend(f.iter().flat_map(|(k, v)| [k.as_str(), v.as_str()])),
        HttpBody::Raw { text, .. } => texts.push(text),
    }
    for t in texts {
        if let Some(start) = t.find("${") {
            let name: String = t[start + 2..].chars().take_while(|c| *c != '}').collect();
            return Err(MoxidizeError::InvalidInput(format!(
                "HttpCall: variable `{name}` has no value (not defined, or not captured by an earlier phase)"
            )));
        }
    }
    Ok(())
}

fn token_still_valid(vars: &TestVariables, name: &str, margin: Duration) -> bool {
    let Some(TestParameter::Text(t)) = vars.inner().get(name) else {
        return false;
    };
    let Some(exp) = jwt_expiry_secs(t) else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    now + margin.as_secs() < exp
}

fn sleep_unless_cancelled(total: Duration, token: &CancellationToken) {
    let end = std::time::Instant::now() + total;
    while std::time::Instant::now() < end && !token.is_cancelled() {
        std::thread::sleep(Duration::from_millis(100).min(total));
    }
}
