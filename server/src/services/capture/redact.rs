//! Secret removal for captured traffic. A redacted value is replaced by a marker
//! carrying a short SHA-256 fingerprint and the original length, so two captures
//! of the same secret can still be correlated without storing it.
use std::collections::BTreeMap;

use serde_json::Value;
use sha2::{Digest, Sha256};

pub const DEFAULT_REDACT_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
];

pub const DEFAULT_REDACT_JSON_KEYS: &[&str] = &[
    "token",
    "api_key",
    "apikey",
    "password",
    "secret",
    "jwt",
    "private_key",
];

pub fn fingerprint(value: &str) -> String {
    let hex = format!("{:x}", Sha256::digest(value.as_bytes()));
    format!(
        "<redacted sha256:{} len:{}>",
        &hex[..12],
        value.chars().count()
    )
}

fn matches(names: &[String], candidate: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(candidate))
}

/// Secrets shorter than this are only redacted where their key or header name gives
/// them away: scrubbing a 3-character value everywhere would mangle ordinary text.
pub const MIN_SCRUB_LEN: usize = 6;

/// Redacts every value of the named headers. `prefix` is the path prefix recorded
/// in `out`, e.g. `request.headers`. The original values are added to `secrets`.
pub fn redact_headers(
    headers: &mut BTreeMap<String, Vec<String>>,
    names: &[String],
    prefix: &str,
    out: &mut Vec<String>,
    secrets: &mut Vec<String>,
) {
    for (name, values) in headers.iter_mut() {
        if matches(names, name) {
            for v in values.iter_mut() {
                secrets.push(v.clone());
                *v = fingerprint(v);
            }
            out.push(format!("{prefix}.{name}"));
        }
    }
}

/// Redacts the value of every object key in `keys`, at any depth, case-insensitively.
/// The original values are added to `secrets`.
pub fn redact_json(
    value: &mut Value,
    keys: &[String],
    path: &str,
    out: &mut Vec<String>,
    secrets: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let child = format!("{path}.{k}");
                if matches(keys, k) {
                    let text = match &*v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    secrets.push(text.clone());
                    *v = Value::String(fingerprint(&text));
                    out.push(child);
                } else {
                    redact_json(v, keys, &child, out, secrets);
                }
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                redact_json(v, keys, &format!("{path}[{i}]"), out, secrets);
            }
        }
        _ => {}
    }
}

/// Replaces every occurrence of a known secret inside `text`. Returns `None` when
/// nothing was found.
pub fn scrub_text(text: &str, secrets: &[String]) -> Option<String> {
    let mut found = false;
    let mut out = text.to_string();
    for secret in secrets {
        if secret.chars().count() >= MIN_SCRUB_LEN && out.contains(secret.as_str()) {
            out = out.replace(secret.as_str(), &fingerprint(secret));
            found = true;
        }
    }
    found.then_some(out)
}

/// Scrubs known secrets out of every string in a JSON document, wherever they
/// appear. This catches a secret echoed under a key nobody thought to list.
pub fn scrub_json(value: &mut Value, path: &str, secrets: &[String], out: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            if let Some(clean) = scrub_text(s, secrets) {
                *s = clean;
                out.push(path.to_string());
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                scrub_json(v, &format!("{path}.{k}"), secrets, out);
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                scrub_json(v, &format!("{path}[{i}]"), secrets, out);
            }
        }
        _ => {}
    }
}

/// Scrubs known secrets out of every header value.
pub fn scrub_headers(
    headers: &mut BTreeMap<String, Vec<String>>,
    prefix: &str,
    secrets: &[String],
    out: &mut Vec<String>,
) {
    for (name, values) in headers.iter_mut() {
        let mut hit = false;
        for v in values.iter_mut() {
            if let Some(clean) = scrub_text(v, secrets) {
                *v = clean;
                hit = true;
            }
        }
        if hit {
            out.push(format!("{prefix}.{name}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fingerprint_is_stable_and_hides_the_value() {
        let a = fingerprint("super-secret");
        assert_eq!(a, fingerprint("super-secret"));
        assert_ne!(a, fingerprint("another"));
        assert!(!a.contains("super-secret"));
        assert!(a.starts_with("<redacted sha256:") && a.ends_with("len:12>"));
    }

    #[test]
    fn headers_are_redacted_case_insensitively_and_every_value() {
        let mut h = BTreeMap::new();
        h.insert("x-api-key".to_string(), vec!["k1".to_string()]);
        h.insert(
            "set-cookie".to_string(),
            vec!["a=1".to_string(), "b=2".to_string()],
        );
        h.insert("x-client-id".to_string(), vec!["abc".to_string()]);
        let mut out = Vec::new();
        let mut secrets = Vec::new();
        redact_headers(
            &mut h,
            &names(&["X-API-Key", "Set-Cookie"]),
            "request.headers",
            &mut out,
            &mut secrets,
        );
        assert_eq!(secrets, vec!["a=1", "b=2", "k1"]);
        assert!(h["x-api-key"][0].starts_with("<redacted"));
        assert!(h["set-cookie"].iter().all(|v| v.starts_with("<redacted")));
        assert_eq!(h["x-client-id"], vec!["abc".to_string()]);
        assert_eq!(
            out,
            vec!["request.headers.set-cookie", "request.headers.x-api-key"]
        );
    }

    #[test]
    fn json_keys_are_redacted_at_any_depth_and_in_arrays() {
        let mut v = json!({
            "agent": "abc",
            "Token": "t0k3n",
            "nested": {"api_key": "key", "list": [{"password": "pw"}, {"ok": 1}]},
            "n": 5
        });
        let mut out = Vec::new();
        let mut secrets = Vec::new();
        redact_json(
            &mut v,
            &names(&["token", "api_key", "password"]),
            "response.body_json",
            &mut out,
            &mut secrets,
        );
        secrets.sort();
        assert_eq!(secrets, vec!["key", "pw", "t0k3n"]);
        let text = v.to_string();
        for secret in ["t0k3n", "\"key\"", "\"pw\""] {
            assert!(!text.contains(secret), "{secret} leaked in {text}");
        }
        assert_eq!(v["agent"], "abc");
        assert_eq!(v["n"], 5);
        assert_eq!(v["nested"]["list"][1]["ok"], 1);
        out.sort();
        assert_eq!(
            out,
            vec![
                "response.body_json.Token",
                "response.body_json.nested.api_key",
                "response.body_json.nested.list[0].password",
            ]
        );
    }

    #[test]
    fn non_string_secret_values_are_redacted_too() {
        let mut v = json!({"secret": {"a": 1}});
        let mut out = Vec::new();
        redact_json(&mut v, &names(&["secret"]), "x", &mut out, &mut Vec::new());
        assert!(v["secret"].as_str().unwrap().starts_with("<redacted"));
    }

    #[test]
    fn fingerprint_matches_between_header_and_body() {
        let mut h = BTreeMap::new();
        h.insert("x-api-key".to_string(), vec!["tok".to_string()]);
        let mut v = json!({"token": "tok"});
        let mut out = Vec::new();
        redact_headers(
            &mut h,
            &names(&["x-api-key"]),
            "h",
            &mut out,
            &mut Vec::new(),
        );
        redact_json(&mut v, &names(&["token"]), "b", &mut out, &mut Vec::new());
        assert_eq!(h["x-api-key"][0], v["token"].as_str().unwrap());
    }

    #[test]
    fn a_secret_echoed_under_an_unlisted_key_is_scrubbed() {
        let secrets = vec!["s3cret-key".to_string()];
        let mut v =
            json!({"echo": "s3cret-key", "nested": [{"msg": "key is s3cret-key ok"}], "n": 1});
        let mut out = Vec::new();
        scrub_json(&mut v, "response.body_json", &secrets, &mut out);
        assert!(!v.to_string().contains("s3cret-key"), "{v}");
        assert_eq!(v["echo"], fingerprint("s3cret-key"));
        assert!(v["nested"][0]["msg"]
            .as_str()
            .unwrap()
            .starts_with("key is <redacted sha256:"));
        assert_eq!(v["n"], 1);
        out.sort();
        assert_eq!(
            out,
            vec![
                "response.body_json.echo",
                "response.body_json.nested[0].msg"
            ]
        );
    }

    #[test]
    fn short_secrets_are_not_scrubbed_from_ordinary_text() {
        let secrets = vec!["abc".to_string()];
        assert!(scrub_text("abcdef", &secrets).is_none());
    }

    #[test]
    fn scrub_text_and_headers_find_secrets_anywhere() {
        let secrets = vec!["tok-123456".to_string()];
        assert_eq!(
            scrub_text("a=tok-123456&b=1", &secrets).unwrap(),
            format!("a={}&b=1", fingerprint("tok-123456"))
        );
        assert!(scrub_text("nothing here", &secrets).is_none());
        let mut h = BTreeMap::new();
        h.insert("location".to_string(), vec!["/x?t=tok-123456".to_string()]);
        h.insert("other".to_string(), vec!["fine".to_string()]);
        let mut out = Vec::new();
        scrub_headers(&mut h, "response.headers", &secrets, &mut out);
        assert!(!h["location"][0].contains("tok-123456"));
        assert_eq!(h["other"][0], "fine");
        assert_eq!(out, vec!["response.headers.location"]);
    }
}
