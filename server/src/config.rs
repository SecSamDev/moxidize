use std::{path::PathBuf, time::Duration};

use crate::services::capture::redact::{DEFAULT_REDACT_HEADERS, DEFAULT_REDACT_JSON_KEYS};

/// Where the TLS certificate chain and key come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsSource {
    /// The pair baked in at compile time (`SERVER_CERTIFICATE` / `SERVER_KEY`).
    Baked,
    /// PEM files read at startup (`MOXIDIZE_TLS_CERT` / `MOXIDIZE_TLS_KEY`).
    Files { cert: PathBuf, key: PathBuf },
}

/// A second listener that serves only the interception proxy, with its own certificate.
/// The application under test trusts one CA and one hostname; this lets the proxy
/// present that certificate while the agent API keeps its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyListen {
    pub address: String,
    pub port: u16,
    pub tls: TlsSource,
}

/// Behaviour of the HTTP interception proxy and its traffic capture.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// Fallback target when neither the run nor the scenario names one. Normalised to
    /// `scheme://host[:port]` with no trailing slash.
    pub upstream: Option<String>,
    /// Forward requests from IPs no moxidize agent registered from (recorded as
    /// unattributed, no scripts run). Off by default.
    pub allow_unknown_clients: bool,
    /// Trust `X-Forwarded-For` when attributing a request to an agent. Off by default:
    /// any client can set it.
    pub trust_xff: bool,
    /// `host:port` targets exempt from the SSRF guard (lab dispatchers on private IPs).
    pub allowed_targets: Vec<String>,
    /// Extra root certificate (PEM) for https targets with a private CA.
    pub upstream_ca: Option<PathBuf>,
    /// Upstream request timeout. `None` disables it. Must exceed the longest
    /// long-poll the application under test uses.
    pub upstream_timeout: Option<Duration>,
    pub max_body_bytes: usize,
    /// Forward the client's `Host` header instead of the target's.
    pub preserve_host: bool,
    /// Request header (lowercase) whose value identifies the application instance;
    /// recorded as `client_id` in captures.
    pub client_id_header: Option<String>,
    /// Setting this turns capture on.
    pub capture_file: Option<PathBuf>,
    /// Decoded bytes kept per body in the capture.
    pub capture_max_body_bytes: usize,
    pub redact_headers: Vec<String>,
    pub redact_json_keys: Vec<String>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            upstream: None,
            allow_unknown_clients: false,
            trust_xff: false,
            allowed_targets: Vec::new(),
            upstream_ca: None,
            upstream_timeout: Some(Duration::from_secs(300)),
            max_body_bytes: 10 * 1024 * 1024,
            preserve_host: true,
            client_id_header: None,
            capture_file: None,
            capture_max_body_bytes: 1024 * 1024,
            redact_headers: DEFAULT_REDACT_HEADERS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            redact_json_keys: DEFAULT_REDACT_JSON_KEYS
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

/// All server configuration sourced from environment variables.
/// Loaded once at startup via [`ServerConfig::from_env`]; the process exits with
/// a human-readable error listing *all* problems rather than panicking on the first.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind the HTTPS server on (default: `0.0.0.0`).
    pub server_address: String,
    /// Port to bind the HTTPS server on.
    pub server_port: u16,
    /// Root of all server state (default: the current directory). See `paths`.
    pub data_dir: PathBuf,
    /// Directory to scan for scenario YAML files (default: `<data dir>/scenarios`).
    pub scenarios_dir: PathBuf,
    /// Directory with profile files: named sets of values chosen per run (default:
    /// `<data dir>/profiles`).
    pub profiles_dir: PathBuf,
    /// Directory to write per-agent log files (default: `<data dir>/logs`).
    pub log_dir: PathBuf,
    /// Usernames that are granted the Admin role (comma-separated). Empty means no
    /// admin users.
    pub admin_users: Vec<String>,
    pub tls: TlsSource,
    pub proxy: ProxyConfig,
    pub proxy_listen: Option<ProxyListen>,
    /// Where finished runs are archived as evidence bundles (default: `<data dir>/archive`).
    pub runs_dir: PathBuf,
    /// Archived bundles older than this are deleted at startup. 0 keeps them forever.
    pub run_retention_days: u64,
}

/// The directory all server state hangs off: `MOXIDIZE_DATA_DIR`, else the current
/// directory (what the server always used). Always absolute, so a changed working
/// directory later cannot move it.
pub fn resolve_data_dir(get: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let dir = get("MOXIDIZE_DATA_DIR")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    std::path::absolute(&dir).unwrap_or(dir)
}

/// The directory profile files are read from: `MOXIDIZE_PROFILES_DIR`, else
/// `<data dir>/profiles`. Startup and reload both go through this.
pub fn resolve_profiles_dir(get: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    get("MOXIDIZE_PROFILES_DIR")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_data_dir(get).join("profiles"))
}

/// The directory scenario files are read from: `SCENARIOS`, else `<data dir>/scenarios`.
/// Startup and reload both go through this so they cannot disagree.
pub fn resolve_scenarios_dir(get: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    get("SCENARIOS")
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_data_dir(get).join("scenarios"))
}

fn parse_bool(name: &str, raw: &str, errors: &mut Vec<String>) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" | "" => false,
        _ => {
            errors.push(format!("{name} '{raw}' is not a boolean (true/false)"));
            false
        }
    }
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn parse_usize(name: &str, raw: &str, errors: &mut Vec<String>) -> Option<usize> {
    match raw.trim().parse::<usize>() {
        Ok(v) => Some(v),
        Err(_) => {
            errors.push(format!("{name} '{raw}' is not a non-negative integer"));
            None
        }
    }
}

/// `http://host:port` or `https://host:port`, nothing else. Returns the normalised base.
fn parse_upstream(raw: &str, errors: &mut Vec<String>) -> Option<String> {
    let name = "MOXIDIZE_PROXY_UPSTREAM";
    let url = match reqwest::Url::parse(raw.trim()) {
        Ok(u) => u,
        Err(e) => {
            errors.push(format!("{name} '{raw}' is not a valid URL: {e}"));
            return None;
        }
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        errors.push(format!(
            "{name} '{raw}' must start with http:// or https://"
        ));
        return None;
    }
    let Some(host) = url.host_str() else {
        errors.push(format!("{name} '{raw}' has no host"));
        return None;
    };
    if url.path() != "/" && !url.path().is_empty() {
        errors.push(format!("{name} '{raw}' must not have a path"));
        return None;
    }
    if url.query().is_some() {
        errors.push(format!("{name} '{raw}' must not have a query"));
        return None;
    }
    Some(match url.port() {
        Some(p) => format!("{}://{}:{}", url.scheme(), host, p),
        None => format!("{}://{}", url.scheme(), host),
    })
}

fn existing_file(name: &str, raw: &str, errors: &mut Vec<String>) -> PathBuf {
    let p = PathBuf::from(raw);
    if !p.is_file() {
        errors.push(format!("{name} '{raw}' is not a readable file"));
    }
    p
}

fn tls_source(
    cert_var: &str,
    key_var: &str,
    get: &dyn Fn(&str) -> Option<String>,
    errors: &mut Vec<String>,
) -> Option<TlsSource> {
    match (get(cert_var), get(key_var)) {
        (None, None) => None,
        (Some(c), Some(k)) => Some(TlsSource::Files {
            cert: existing_file(cert_var, &c, errors),
            key: existing_file(key_var, &k, errors),
        }),
        _ => {
            errors.push(format!("{cert_var} and {key_var} must be set together"));
            None
        }
    }
}

impl ServerConfig {
    /// Load and validate all configuration from environment variables.
    ///
    /// Returns `Err` with a newline-separated list of all problems found, so the
    /// operator sees every misconfiguration in one startup failure rather than
    /// having to fix them one at a time.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(&|k| std::env::var(k).ok())
    }

    /// Same as [`Self::from_env`] with the variable source injected, so tests do not
    /// have to mutate the process environment.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut errors: Vec<String> = Vec::new();

        let server_address = get("SERVER_ADDRESS").unwrap_or_else(|| "0.0.0.0".into());

        let server_port_str = get("SERVER_PORT").unwrap_or_else(|| crate::SERVER_PORT.to_string());
        let server_port = match server_port_str.parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                errors.push(format!(
                    "SERVER_PORT '{}' is not a valid port number (1–65535)",
                    server_port_str
                ));
                0
            }
        };

        let data_dir = resolve_data_dir(get);
        let scenarios_dir = resolve_scenarios_dir(get);
        let profiles_dir = resolve_profiles_dir(get);

        if scenarios_dir.exists() && !scenarios_dir.is_dir() {
            errors.push(format!(
                "SCENARIOS path '{}' exists but is not a directory",
                scenarios_dir.display()
            ));
        }

        let log_dir = get("MOXIDIZE_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| data_dir.join("logs"));

        let admin_users: Vec<String> = parse_csv(&get("ADMIN_USERS").unwrap_or_default());

        let tls = tls_source("MOXIDIZE_TLS_CERT", "MOXIDIZE_TLS_KEY", get, &mut errors)
            .unwrap_or(TlsSource::Baked);

        let mut proxy = ProxyConfig::default();
        if let Some(raw) = get("MOXIDIZE_PROXY_UPSTREAM") {
            proxy.upstream = parse_upstream(&raw, &mut errors);
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS") {
            proxy.allow_unknown_clients =
                parse_bool("MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS", &raw, &mut errors);
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_TRUST_XFF") {
            proxy.trust_xff = parse_bool("MOXIDIZE_PROXY_TRUST_XFF", &raw, &mut errors);
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_PRESERVE_HOST") {
            proxy.preserve_host = parse_bool("MOXIDIZE_PROXY_PRESERVE_HOST", &raw, &mut errors);
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_ALLOWED_TARGETS") {
            proxy.allowed_targets = parse_csv(&raw);
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_UPSTREAM_CA") {
            proxy.upstream_ca = Some(existing_file(
                "MOXIDIZE_PROXY_UPSTREAM_CA",
                &raw,
                &mut errors,
            ));
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_UPSTREAM_TIMEOUT_SECS") {
            if let Some(secs) =
                parse_usize("MOXIDIZE_PROXY_UPSTREAM_TIMEOUT_SECS", &raw, &mut errors)
            {
                proxy.upstream_timeout = (secs > 0).then(|| Duration::from_secs(secs as u64));
            }
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_MAX_BODY_BYTES") {
            if let Some(n) = parse_usize("MOXIDIZE_PROXY_MAX_BODY_BYTES", &raw, &mut errors) {
                proxy.max_body_bytes = n;
            }
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_CLIENT_ID_HEADER") {
            let name = raw.trim().to_ascii_lowercase();
            if name.is_empty() {
                // unset
            } else if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                proxy.client_id_header = Some(name);
            } else {
                errors.push(format!(
                    "MOXIDIZE_PROXY_CLIENT_ID_HEADER '{raw}' is not a valid header name"
                ));
            }
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_CAPTURE_FILE") {
            if !raw.trim().is_empty() {
                proxy.capture_file = Some(PathBuf::from(raw.trim()));
            }
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_CAPTURE_MAX_BODY") {
            if let Some(n) = parse_usize("MOXIDIZE_PROXY_CAPTURE_MAX_BODY", &raw, &mut errors) {
                proxy.capture_max_body_bytes = n;
            }
        }
        // "none" (or an empty value) switches a redaction list off; used by the
        // negative test that proves the redaction check can fail.
        if let Some(raw) = get("MOXIDIZE_PROXY_REDACT_HEADERS") {
            proxy.redact_headers = parse_csv(&raw)
                .into_iter()
                .filter(|s| s != "none")
                .collect();
        }
        if let Some(raw) = get("MOXIDIZE_PROXY_REDACT_JSON_KEYS") {
            proxy.redact_json_keys = parse_csv(&raw)
                .into_iter()
                .filter(|s| s != "none")
                .collect();
        }

        let proxy_listen = match get("MOXIDIZE_PROXY_LISTEN") {
            None => {
                for var in ["MOXIDIZE_PROXY_TLS_CERT", "MOXIDIZE_PROXY_TLS_KEY"] {
                    if get(var).is_some() {
                        errors.push(format!("{var} is set but MOXIDIZE_PROXY_LISTEN is not"));
                    }
                }
                None
            }
            Some(raw) => {
                let raw = raw.trim().to_string();
                let parsed = raw
                    .rsplit_once(':')
                    .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h.to_string(), p)));
                match parsed {
                    Some((address, port)) if !address.is_empty() => {
                        let own = tls_source(
                            "MOXIDIZE_PROXY_TLS_CERT",
                            "MOXIDIZE_PROXY_TLS_KEY",
                            get,
                            &mut errors,
                        );
                        Some(ProxyListen {
                            address,
                            port,
                            tls: own.unwrap_or_else(|| tls.clone()),
                        })
                    }
                    _ => {
                        errors.push(format!("MOXIDIZE_PROXY_LISTEN '{raw}' must be host:port"));
                        None
                    }
                }
            }
        };

        let runs_dir = get("MOXIDIZE_RUNS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                // Bundles written before the directory was renamed stay visible.
                let (archive, old) = (data_dir.join("archive"), data_dir.join("runs"));
                if !archive.exists() && old.join("index.jsonl").is_file() {
                    old
                } else {
                    archive
                }
            });
        let run_retention_days = match get("MOXIDIZE_RUN_RETENTION_DAYS") {
            Some(raw) => {
                parse_usize("MOXIDIZE_RUN_RETENTION_DAYS", &raw, &mut errors).unwrap_or(90) as u64
            }
            None => 90,
        };

        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }

        Ok(Self {
            server_address,
            server_port,
            data_dir,
            scenarios_dir,
            profiles_dir,
            log_dir,
            admin_users,
            tls,
            proxy,
            proxy_listen,
            runs_dir,
            run_retention_days,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    fn temp_file(name: &str) -> String {
        let p = std::env::temp_dir().join(format!("mox-cfg-{}-{}", name, std::process::id()));
        std::fs::write(&p, "x").unwrap();
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn defaults_keep_the_previous_behaviour() {
        let cfg = ServerConfig::from_lookup(&lookup(&[])).unwrap();
        assert_eq!(cfg.tls, TlsSource::Baked);
        assert!(cfg.proxy.capture_file.is_none());
        assert!(!cfg.proxy.allow_unknown_clients);
        assert!(!cfg.proxy.trust_xff);
        assert!(cfg.proxy.client_id_header.is_none());
        assert!(cfg.proxy_listen.is_none());
        assert_eq!(cfg.proxy.upstream_timeout, Some(Duration::from_secs(300)));
        assert!(cfg.proxy.redact_headers.contains(&"x-api-key".to_string()));
    }

    #[test]
    fn one_data_dir_decides_where_everything_defaults_to() {
        let root = std::env::temp_dir().join("mox-data-dir-defaults");
        let data = root.join("lib");
        let logs = root.join("log");
        let scenarios = root.join("etc");
        let path = |p: &PathBuf| p.to_string_lossy().into_owned();
        let c = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_DATA_DIR", &path(&data))])).unwrap();
        assert_eq!(c.data_dir, data);
        assert_eq!(c.runs_dir, data.join("archive"));
        assert_eq!(c.log_dir, data.join("logs"));
        assert_eq!(c.scenarios_dir, data.join("scenarios"));
        let o = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_DATA_DIR", &path(&data)),
            ("MOXIDIZE_LOG_DIR", &path(&logs)),
            ("SCENARIOS", &path(&scenarios)),
        ]))
        .unwrap();
        assert_eq!(o.log_dir, logs);
        assert_eq!(o.scenarios_dir, scenarios);
        let relative =
            ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_DATA_DIR", "state")])).unwrap();
        assert!(relative.data_dir.is_absolute());
    }

    #[test]
    fn bundles_in_the_old_runs_directory_are_still_found() {
        let dir = std::env::temp_dir().join(format!("mox-old-runs-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("runs")).unwrap();
        std::fs::write(dir.join("runs/index.jsonl"), "").unwrap();
        let data = dir.to_string_lossy().into_owned();
        let c =
            ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_DATA_DIR", data.as_str())])).unwrap();
        assert_eq!(c.runs_dir, dir.join("runs"));
        std::fs::create_dir_all(dir.join("archive")).unwrap();
        let c =
            ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_DATA_DIR", data.as_str())])).unwrap();
        assert_eq!(c.runs_dir, dir.join("archive"));
    }

    #[test]
    fn evidence_settings_have_defaults_and_can_be_overridden() {
        let d = ServerConfig::from_lookup(&lookup(&[])).unwrap();
        assert_eq!(d.runs_dir, d.data_dir.join("archive"));
        assert_eq!(d.run_retention_days, 90);
        let c = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_RUNS_DIR", "/var/lib/moxidize/runs"),
            ("MOXIDIZE_RUN_RETENTION_DAYS", "0"),
        ]))
        .unwrap();
        assert_eq!(c.runs_dir, PathBuf::from("/var/lib/moxidize/runs"));
        assert_eq!(c.run_retention_days, 0);
        let bad = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_RUN_RETENTION_DAYS", "soon")]))
            .unwrap_err();
        assert!(bad.contains("MOXIDIZE_RUN_RETENTION_DAYS"), "{bad}");
    }

    #[test]
    fn proxy_settings_are_read() {
        let ca = temp_file("ca");
        let cfg = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_PROXY_UPSTREAM", "http://10.1.2.3:29080/"),
            ("MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS", "true"),
            ("MOXIDIZE_PROXY_TRUST_XFF", "yes"),
            (
                "MOXIDIZE_PROXY_ALLOWED_TARGETS",
                "10.1.2.3:29080, lab.local:443",
            ),
            ("MOXIDIZE_PROXY_UPSTREAM_CA", &ca),
            ("MOXIDIZE_PROXY_UPSTREAM_TIMEOUT_SECS", "0"),
            ("MOXIDIZE_PROXY_MAX_BODY_BYTES", "1024"),
            ("MOXIDIZE_PROXY_CLIENT_ID_HEADER", "X-Client-ID"),
            ("MOXIDIZE_PROXY_CAPTURE_FILE", "/tmp/c.jsonl"),
            ("MOXIDIZE_PROXY_REDACT_HEADERS", "none"),
            ("MOXIDIZE_PROXY_REDACT_JSON_KEYS", "token, pin"),
        ]))
        .unwrap();
        let p = cfg.proxy;
        assert_eq!(p.upstream.as_deref(), Some("http://10.1.2.3:29080"));
        assert!(p.allow_unknown_clients && p.trust_xff);
        assert_eq!(p.allowed_targets, vec!["10.1.2.3:29080", "lab.local:443"]);
        assert_eq!(p.upstream_timeout, None);
        assert_eq!(p.max_body_bytes, 1024);
        assert_eq!(p.client_id_header.as_deref(), Some("x-client-id"));
        assert_eq!(p.capture_file, Some(PathBuf::from("/tmp/c.jsonl")));
        assert!(p.redact_headers.is_empty());
        assert_eq!(p.redact_json_keys, vec!["token", "pin"]);
    }

    #[test]
    fn runtime_tls_needs_both_files_and_they_must_exist() {
        let cert = temp_file("cert");
        let key = temp_file("key");
        let cfg = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_TLS_CERT", &cert),
            ("MOXIDIZE_TLS_KEY", &key),
        ]))
        .unwrap();
        assert_eq!(
            cfg.tls,
            TlsSource::Files {
                cert: cert.clone().into(),
                key: key.into()
            }
        );

        let half = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_TLS_CERT", &cert)])).unwrap_err();
        assert!(half.contains("must be set together"), "{half}");

        let missing = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_TLS_CERT", "/nonexistent/cert.pem"),
            ("MOXIDIZE_TLS_KEY", "/nonexistent/key.pem"),
        ]))
        .unwrap_err();
        assert!(missing.contains("MOXIDIZE_TLS_CERT") && missing.contains("MOXIDIZE_TLS_KEY"));
    }

    #[test]
    fn every_problem_is_reported_together() {
        let err = ServerConfig::from_lookup(&lookup(&[
            ("SERVER_PORT", "nope"),
            ("MOXIDIZE_PROXY_UPSTREAM", "ftp://x"),
            ("MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS", "maybe"),
            ("MOXIDIZE_PROXY_MAX_BODY_BYTES", "-1"),
            ("MOXIDIZE_PROXY_CLIENT_ID_HEADER", "bad header"),
            ("MOXIDIZE_PROXY_LISTEN", "no-port"),
        ]))
        .unwrap_err();
        for expected in [
            "SERVER_PORT",
            "MOXIDIZE_PROXY_UPSTREAM",
            "MOXIDIZE_PROXY_ALLOW_UNKNOWN_CLIENTS",
            "MOXIDIZE_PROXY_MAX_BODY_BYTES",
            "MOXIDIZE_PROXY_CLIENT_ID_HEADER",
            "MOXIDIZE_PROXY_LISTEN",
        ] {
            assert!(err.contains(expected), "missing {expected} in:\n{err}");
        }
    }

    #[test]
    fn upstream_must_be_a_bare_http_origin() {
        for bad in [
            "not a url",
            "ftp://host",
            "http://host/path",
            "http://host?x=1",
            "http://",
        ] {
            let err = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXY_UPSTREAM", bad)]))
                .unwrap_err();
            assert!(err.contains("MOXIDIZE_PROXY_UPSTREAM"), "{bad}: {err}");
        }
        let ok = ServerConfig::from_lookup(&lookup(&[(
            "MOXIDIZE_PROXY_UPSTREAM",
            "https://lab.example",
        )]))
        .unwrap();
        assert_eq!(ok.proxy.upstream.as_deref(), Some("https://lab.example"));
    }

    #[test]
    fn dedicated_listener_uses_its_own_certificate_or_falls_back() {
        let cert = temp_file("lcert");
        let key = temp_file("lkey");
        let own = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_PROXY_LISTEN", "0.0.0.0:8443"),
            ("MOXIDIZE_PROXY_TLS_CERT", &cert),
            ("MOXIDIZE_PROXY_TLS_KEY", &key),
        ]))
        .unwrap();
        let l = own.proxy_listen.unwrap();
        assert_eq!((l.address.as_str(), l.port), ("0.0.0.0", 8443));
        assert!(matches!(l.tls, TlsSource::Files { .. }));

        let shared =
            ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXY_LISTEN", "127.0.0.1:9000")]))
                .unwrap();
        assert_eq!(shared.proxy_listen.unwrap().tls, TlsSource::Baked);

        let orphan =
            ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXY_TLS_CERT", &cert)])).unwrap_err();
        assert!(orphan.contains("MOXIDIZE_PROXY_LISTEN is not"), "{orphan}");
    }
}
