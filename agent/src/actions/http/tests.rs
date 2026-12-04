use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::sync_channel,
        Arc,
    },
};

use moxidize_core::{
    err::MoxidizeError, parameters::ScenarioParameters, parameters::TestParameter,
    parameters::TestParameters, variables::TestVariables,
};

use super::*;

/// A one-thread HTTP/1.1 server answering from `script(request_text, request_number)` with
/// `(status, body)`, and counting requests.
fn serve<F>(script: F) -> (String, Arc<AtomicUsize>)
where
    F: Fn(&str, usize) -> (u16, String) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut buf = vec![0u8; 16 * 1024];
            let mut got = 0;
            // Read until the head and the declared body are complete.
            loop {
                let n = stream.read(&mut buf[got..]).unwrap_or(0);
                if n == 0 {
                    break;
                }
                got += n;
                let text = String::from_utf8_lossy(&buf[..got]).to_string();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let len = text[..head_end]
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if got >= head_end + 4 + len {
                        break;
                    }
                }
            }
            let req = String::from_utf8_lossy(&buf[..got]).to_string();
            let n = seen.fetch_add(1, Ordering::SeqCst) + 1;
            let (status, body) = script(&req, n);
            let resp = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (base, count)
}

fn params(json: serde_json::Value) -> TestParameters {
    let sp: ScenarioParameters = serde_json::from_value(json).unwrap();
    (&sp).into()
}

fn run(
    p: serde_json::Value,
    vars: &TestVariables,
) -> (MoxidizeResult<()>, BTreeMap<String, TaskOutput>) {
    let (tx, rx) = sync_channel(16);
    let res = http_call(&params(p), vars, &tx, &CancellationToken::new());
    let mut outputs = BTreeMap::new();
    while let Ok(StateEffect::RecordOutputs(o)) = rx.try_recv() {
        outputs.extend(o);
    }
    (res, outputs)
}

#[test]
fn login_captures_a_secret_token_from_a_form_post() {
    let (base, _) = serve(|req, _| {
        assert!(req.starts_with("POST /token "), "{req}");
        assert!(req.contains("grant_type=password"), "{req}");
        assert!(req.contains("username=bob"), "{req}");
        (
            200,
            r#"{"access_token":"abc.def.ghi","expires_in":900}"#.into(),
        )
    });
    let (res, out) = run(
        serde_json::json!({
            "method": "POST", "url": format!("{base}/token"), "proxy": "none",
            "form": {"grant_type": "password", "username": "bob"},
            "capture": {"tok": "/access_token", "ttl": "/expires_in"},
            "secret": ["tok"],
        }),
        &TestVariables::default(),
    );
    res.unwrap();
    assert_eq!(
        out["tok"],
        TaskOutput {
            value: "abc.def.ghi".into(),
            secret: true
        }
    );
    assert_eq!(
        out["ttl"],
        TaskOutput {
            value: "900".into(),
            secret: false
        }
    );
}

#[test]
fn headers_query_and_json_body_are_sent() {
    let (base, _) = serve(|req, _| {
        assert!(req.starts_with("POST /items?page=2 "), "{req}");
        assert!(
            req.to_ascii_lowercase().contains("cookie: auth=tok123"),
            "{req}"
        );
        assert!(req.contains(r#""name":"r1""#), "{req}");
        (201, r#"{"id":"42"}"#.into())
    });
    let (res, out) = run(
        serde_json::json!({
            "method": "POST", "url": format!("{base}/items"), "proxy": "none",
            "headers": {"Cookie": "auth=tok123"}, "query": {"page": 2},
            "json": {"name": "r1"}, "expect_status": [201], "capture": {"id": "/id"},
        }),
        &TestVariables::default(),
    );
    res.unwrap();
    assert_eq!(out["id"].value, "42");
}

#[test]
fn a_post_is_not_repeated_after_a_server_error() {
    let (base, count) = serve(|_, _| (500, "boom".into()));
    let (res, _) = run(
        serde_json::json!({"method": "POST", "url": format!("{base}/x"), "proxy": "none",
            "retries": 3, "retry_delay": "10ms"}),
        &TestVariables::default(),
    );
    assert!(matches!(res, Err(MoxidizeError::Other(m)) if m.contains("answered 500")));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn a_get_is_retried_until_it_succeeds() {
    let (base, count) = serve(|_, n| {
        if n < 3 {
            (503, "{}".into())
        } else {
            (200, "{}".into())
        }
    });
    let (res, _) = run(
        serde_json::json!({"url": format!("{base}/x"), "proxy": "none",
            "retries": 3, "retry_delay": "10ms"}),
        &TestVariables::default(),
    );
    res.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

#[test]
fn unexpected_status_fails_and_quotes_the_answer() {
    let (base, _) = serve(|_, _| (404, r#"{"error":"missing"}"#.into()));
    let (res, _) = run(
        serde_json::json!({"url": format!("{base}/x?secret=1"), "proxy": "none"}),
        &TestVariables::default(),
    );
    let Err(MoxidizeError::Other(m)) = res else {
        panic!("expected an error")
    };
    assert!(m.contains("404") && m.contains("missing"), "{m}");
    assert!(
        !m.contains("secret=1"),
        "the query string must not appear in errors: {m}"
    );
}

#[test]
fn tolerated_status_passes() {
    let (base, _) = serve(|_, _| (404, "{}".into()));
    let (res, _) = run(
        serde_json::json!({"method": "DELETE", "url": format!("{base}/x"), "proxy": "none",
            "expect_status": [200, 204, 404]}),
        &TestVariables::default(),
    );
    res.unwrap();
}

#[test]
fn values_found_are_kept_when_a_later_check_fails() {
    let (base, _) = serve(|_, _| (201, r#"{"id":"7","state":"bad"}"#.into()));
    let (res, out) = run(
        serde_json::json!({"method": "POST", "url": format!("{base}/x"), "proxy": "none",
            "expect_status": [201], "capture": {"id": "/id", "gone": "/nothing"},
            "expect_json": {"/state": "good"}}),
        &TestVariables::default(),
    );
    let Err(MoxidizeError::Other(m)) = res else {
        panic!("expected an error")
    };
    assert!(m.contains("gone") && m.contains("/state"), "{m}");
    assert_eq!(
        out["id"].value, "7",
        "the id is still reported so cleanup can use it"
    );
}

#[test]
fn an_unresolved_variable_is_refused_before_sending() {
    let (base, count) = serve(|_, _| (200, "{}".into()));
    let (res, _) = run(
        serde_json::json!({"url": format!("{base}/rules/${{rule_id}}"), "proxy": "none"}),
        &TestVariables::default(),
    );
    assert!(matches!(res, Err(MoxidizeError::InvalidInput(m)) if m.contains("rule_id")));
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

fn jwt_expiring_in(secs: i64) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + secs;
    // base64url without padding of {"exp":<exp>}; the helper only needs to decode it, so encode
    // by hand here.
    let payload = format!(r#"{{"exp":{exp}}}"#);
    let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in payload.as_bytes().chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, b)| a | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(table[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    format!("h.{out}.s")
}

#[test]
fn jwt_expiry_is_read_and_reused_only_while_valid() {
    assert!(jwt_expiry_secs("not-a-jwt").is_none());
    let mut vars = TestVariables::default();
    vars.0
        .insert("tok".into(), TestParameter::Text(jwt_expiring_in(900)));
    let (base, count) = serve(|_, _| (200, "{}".into()));
    let call = serde_json::json!({"url": format!("{base}/login"), "proxy": "none",
        "reuse_token": "tok", "reuse_margin": "60s"});
    run(call.clone(), &vars).0.unwrap();
    assert_eq!(
        count.load(Ordering::SeqCst),
        0,
        "a valid token skips the request"
    );

    vars.0
        .insert("tok".into(), TestParameter::Text(jwt_expiring_in(30)));
    run(call, &vars).0.unwrap();
    assert_eq!(
        count.load(Ordering::SeqCst),
        1,
        "a token about to expire logs in again"
    );
}

#[test]
fn base64_accepts_standard_and_url_safe_alphabets() {
    assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
    assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
    assert_eq!(
        base64_decode("-_8").unwrap(),
        base64_decode("+/8=").unwrap()
    );
    assert!(base64_decode("a$b").is_none());
}

#[test]
fn poll_waits_until_an_item_matches_and_saves_values_from_it() {
    let (base, count) = serve(|_, n| {
        if n < 3 {
            (
                200,
                r#"{"collection":[{"id":"x","state":"closed"}]}"#.into(),
            )
        } else {
            (
                200,
                r#"{"collection":[{"id":"x","state":"closed"},{"id":"a9","state":"open","rule":{"id":"7"}}]}"#
                    .into(),
            )
        }
    });
    let (res, out) = run(
        serde_json::json!({"url": format!("{base}/alerts"), "proxy": "none",
            "poll": {"interval": "20ms", "timeout": "5s", "items": "/collection",
                     "match": {"/rule/id": 7, "/state": ["open", "inreview"]},
                     "capture": {"alert_id": "/id"}}}),
        &TestVariables::default(),
    );
    res.unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 3);
    assert_eq!(out["alert_id"].value, "a9");
}

#[test]
fn poll_gives_up_at_the_timeout_and_says_what_it_last_saw() {
    let (base, count) = serve(|_, _| (200, r#"{"collection":[]}"#.into()));
    let (res, _) = run(
        serde_json::json!({"url": format!("{base}/alerts"), "proxy": "none",
            "poll": {"interval": "20ms", "timeout": "150ms", "items": "/collection",
                     "match": {"/state": "open"}}}),
        &TestVariables::default(),
    );
    let Err(MoxidizeError::Other(m)) = res else {
        panic!("expected a timeout")
    };
    assert!(
        m.contains("did not match") && m.contains("0 item(s)"),
        "{m}"
    );
    assert!(count.load(Ordering::SeqCst) >= 2);
}

#[test]
fn poll_stops_at_once_when_an_item_satisfies_fail_if() {
    let (base, count) = serve(|_, _| (200, r#"{"collection":[{"error":"boom"}]}"#.into()));
    let (res, _) = run(
        serde_json::json!({"url": format!("{base}/x"), "proxy": "none",
            "poll": {"interval": "20ms", "timeout": "5s", "items": "/collection",
                     "match": {"/done": true}, "fail_if": {"/error": {"exists": true}}}}),
        &TestVariables::default(),
    );
    assert!(matches!(res, Err(MoxidizeError::Other(m)) if m.contains("fail_if")));
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn poll_keeps_going_through_errors_until_the_service_answers() {
    let (base, _) = serve(|_, n| match n {
        1 => (404, "{}".into()),
        2 => (503, "{}".into()),
        _ => (200, r#"{"numResults": 4}"#.into()),
    });
    let (res, out) = run(
        serde_json::json!({"url": format!("{base}/x"), "proxy": "none",
            "poll": {"interval": "20ms", "timeout": "5s", "match": {"/numResults": {"gt": 0}},
                     "capture": {"n": "/numResults"}}}),
        &TestVariables::default(),
    );
    res.unwrap();
    assert_eq!(out["n"].value, "4");
}
