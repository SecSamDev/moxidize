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
    // OAuth2 token endpoints: the answer carries these and the request a client secret.
    "access_token",
    "refresh_token",
    "id_token",
    "client_secret",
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

/// Whether a variable or parameter name looks like a credential: it contains one of the
/// default secret key names, `pass`, or `cert`, or ends in `_key` (`service_password`,
/// `client_secret_b64`, `ca_cert_b64`, `signing_key`). Used where the names come from users
/// (profile variables, scenario parameters), unlike the exact names of captured traffic.
pub fn is_credential_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    DEFAULT_REDACT_JSON_KEYS.iter().any(|s| lower.contains(s))
        || lower.contains("pass")
        || lower.ends_with("_key")
        || lower.contains("cert")
}

/// Like [`redact_json`], but a key is also redacted when its name looks like a credential
/// ([`is_credential_name`]). Only text values are touched: a counter such as `passed` or a
/// boolean under a name that happens to contain `pass` stays as it is.
pub fn redact_json_credentials(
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
                let by_name = matches(keys, k) || (is_credential_name(k) && v.is_string());
                if by_name {
                    let text = match &*v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    secrets.push(text.clone());
                    *v = Value::String(fingerprint(&text));
                    out.push(child);
                } else {
                    redact_json_credentials(v, keys, &child, out, secrets);
                }
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter_mut().enumerate() {
                redact_json_credentials(v, keys, &format!("{path}[{i}]"), out, secrets);
            }
        }
        _ => {}
    }
}

/// Redacts the value of every `key=value` pair of a query string or form body whose key
/// is in `keys` (case-insensitive). The original values, as written and percent-decoded,
/// are added to `secrets`.
pub fn redact_form(
    text: &str,
    keys: &[String],
    path: &str,
    out: &mut Vec<String>,
    secrets: &mut Vec<String>,
) -> String {
    let mut changed = false;
    let pairs: Vec<String> = text
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) if matches(keys, &percent_decode(k)) => {
                secrets.push(v.to_string());
                let decoded = percent_decode(v);
                if decoded != v {
                    secrets.push(decoded.clone());
                }
                if !changed {
                    out.push(path.to_string());
                    changed = true;
                }
                format!("{k}={}", fingerprint(&decoded))
            }
            _ => pair.to_string(),
        })
        .collect();
    pairs.join("&")
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len()
                && bytes[i + 1].is_ascii_hexdigit()
                && bytes[i + 2].is_ascii_hexdigit() =>
            {
                out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap_or(b'%'));
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Secret values learned from redacted fields, kept per run so one run's secrets are not
/// scrubbed out of another's traffic and memory stays bounded: at most
/// [`MAX_SECRETS_PER_RUN`] values per run (the oldest are forgotten first) and
/// [`MAX_TRACKED_RUNS`] runs (the least recently started are forgotten first).
#[derive(Default)]
pub struct KnownSecrets {
    runs: std::collections::VecDeque<(String, std::collections::VecDeque<String>)>,
}

pub const MAX_SECRETS_PER_RUN: usize = 256;
pub const MAX_TRACKED_RUNS: usize = 64;

impl KnownSecrets {
    /// Remembers `secrets` for `run` (`None` for traffic no run owns) and returns every
    /// secret that applies to it: the run's own and those of unowned traffic.
    pub fn learn(&mut self, run: Option<&str>, secrets: Vec<String>) -> Vec<String> {
        let key = run.unwrap_or("");
        let at = match self.runs.iter().position(|(k, _)| k == key) {
            Some(at) => at,
            None => {
                if self.runs.len() >= MAX_TRACKED_RUNS {
                    // Never evict the unowned bucket: it has no run to end.
                    let victim = self.runs.iter().position(|(k, _)| !k.is_empty());
                    self.runs.remove(victim.unwrap_or(0));
                }
                self.runs.push_back((key.to_string(), Default::default()));
                self.runs.len() - 1
            }
        };
        let list = &mut self.runs[at].1;
        for s in secrets {
            if s.chars().count() >= MIN_SCRUB_LEN && !list.contains(&s) {
                if list.len() >= MAX_SECRETS_PER_RUN {
                    list.pop_front();
                }
                list.push_back(s);
            }
        }
        self.runs
            .iter()
            .filter(|(k, _)| k == key || k.is_empty())
            .flat_map(|(_, l)| l.iter().cloned())
            .collect()
    }

    pub fn tracked_runs(&self) -> usize {
        self.runs.len()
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

    #[test]
    fn should_redact_query_and_form_values_by_key() {
        let mut out = Vec::new();
        let mut secrets = Vec::new();
        let clean = redact_form(
            "user=ana&Token=abc%2F123456&n=1",
            &names(&["token"]),
            "request.query",
            &mut out,
            &mut secrets,
        );
        assert!(clean.starts_with("user=ana&Token=<redacted"), "{clean}");
        assert!(clean.ends_with("&n=1"));
        assert!(!clean.contains("abc"));
        assert!(secrets.contains(&"abc/123456".to_string()));
        assert_eq!(out, vec!["request.query"]);
    }

    #[test]
    fn should_bound_what_is_remembered_per_run_and_in_total() {
        let mut known = KnownSecrets::default();
        for i in 0..(MAX_SECRETS_PER_RUN + 50) {
            known.learn(Some("r1"), vec![format!("secret-value-{i}")]);
        }
        let all = known.learn(Some("r1"), vec![]);
        assert_eq!(all.len(), MAX_SECRETS_PER_RUN);
        assert!(
            !all.contains(&"secret-value-0".to_string()),
            "oldest forgotten"
        );
        for i in 0..(MAX_TRACKED_RUNS + 10) {
            known.learn(Some(&format!("run-{i}")), vec!["another-secret".into()]);
        }
        assert_eq!(known.tracked_runs(), MAX_TRACKED_RUNS);
    }

    #[test]
    fn should_not_scrub_one_runs_secrets_from_another_run() {
        let mut known = KnownSecrets::default();
        known.learn(Some("a"), vec!["only-in-run-a".into()]);
        known.learn(None, vec!["seen-anywhere".into()]);
        let b = known.learn(Some("b"), vec![]);
        assert_eq!(b, vec!["seen-anywhere".to_string()]);
    }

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
    fn credential_like_names_are_recognised_and_ordinary_ones_are_not() {
        for yes in [
            "service_password",
            "service_client_secret",
            "ca_cert_b64",
            "x_token",
            "signing_key",
            "API_KEY",
        ] {
            assert!(is_credential_name(yes), "{yes}");
        }
        for no in [
            "hostname",
            "version",
            "service_url",
            "service_user",
            "arch",
            "keyboard",
        ] {
            assert!(!is_credential_name(no), "{no}");
        }
    }

    #[test]
    fn credential_names_are_redacted_in_run_json_but_numbers_are_kept() {
        let mut v = json!({
            "profile_values": {"version": "8.14.0"},
            "scenario": {"variables": {
                "service_password": "p4ss-w0rd-1",
                "service_client_secret": "s3cr3t-valu3",
                "service_url": "https://service.example"
            }},
            "passed": 3,
            "pass_count": 7
        });
        let mut out = Vec::new();
        let mut secrets = Vec::new();
        redact_json_credentials(&mut v, &names(&["token"]), "run", &mut out, &mut secrets);
        secrets.sort();
        assert_eq!(secrets, vec!["p4ss-w0rd-1", "s3cr3t-valu3"]);
        let text = v.to_string();
        assert!(
            !text.contains("p4ss-w0rd-1") && !text.contains("s3cr3t-valu3"),
            "{text}"
        );
        assert_eq!(
            v["scenario"]["variables"]["service_url"],
            "https://service.example"
        );
        assert_eq!(v["profile_values"]["version"], "8.14.0");
        assert_eq!(v["passed"], 3);
        assert_eq!(v["pass_count"], 7);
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
