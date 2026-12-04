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

/// A credential read from the environment. `Debug` never shows it, so a config dump
/// in a log or an error cannot leak it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    /// The value itself: only for building the request that needs it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// How the server checks the hypervisor API's certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolTls {
    /// The built-in public roots.
    System,
    /// Only this CA (PEM), e.g. the hypervisor's own root CA.
    CaFile(PathBuf),
    /// No check at all (opt-in, logged at startup).
    Insecure,
}

/// One VM of the pool: its id on the hypervisor and the hostname its moxidize agent
/// registers with. The hostname is compared case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolVm {
    pub vmid: u32,
    pub hostname: String,
}

/// A Proxmox VE pool of snapshot VMs for `requires_fresh_machine` scenes. Only the
/// VMs listed here are ever touched.
#[derive(Debug, Clone)]
pub struct VmPoolConfig {
    /// `https://host:port`, no trailing slash.
    pub url: String,
    pub token_id: Secret,
    pub token_secret: Secret,
    pub node: String,
    pub tls: PoolTls,
    pub vms: Vec<PoolVm>,
    /// Snapshot every VM is rolled back to before a lease (default `Init`).
    pub snapshot: String,
    /// Time allowed for the rollback and start, and then again for the agent to
    /// reconnect (default 600 s).
    pub agent_timeout: Duration,
    /// Longest a lease may hold its VM; then the scene's remaining tasks fail and the VM
    /// is released, so two runs waiting on each other's VMs cannot hold them forever
    /// (default 4 h; `0` gives `None`: no limit).
    pub max_lease: Option<Duration>,
    /// Most pool VMs that may be leased at once across all runs (default: no limit beyond the
    /// size of the list). Per-machine scenes wait for a VM to be released when it is reached.
    pub max_vms: Option<usize>,
}

impl VmPoolConfig {
    /// The pool VM whose agent registers with `hostname`.
    pub fn vm_for_hostname(&self, hostname: &str) -> Option<&PoolVm> {
        self.vms
            .iter()
            .find(|vm| vm.hostname.eq_ignore_ascii_case(hostname))
    }

    /// Whether an agent with this hostname is a pool VM (and so only gets leased work).
    pub fn is_pool_hostname(&self, hostname: &str) -> bool {
        self.vm_for_hostname(hostname).is_some()
    }

    pub fn vm(&self, vmid: u32) -> Option<&PoolVm> {
        self.vms.iter().find(|vm| vm.vmid == vmid)
    }
}

const POOL_URL: &str = "MOXIDIZE_PROXMOX_URL";
const POOL_TOKEN_ID: &str = "MOXIDIZE_PROXMOX_TOKEN_ID";
const POOL_TOKEN_SECRET: &str = "MOXIDIZE_PROXMOX_TOKEN_SECRET";
const POOL_NODE: &str = "MOXIDIZE_PROXMOX_NODE";
const POOL_VMS: &str = "MOXIDIZE_PROXMOX_VMS";
const POOL_CA_FILE: &str = "MOXIDIZE_PROXMOX_CA_FILE";
const POOL_INSECURE: &str = "MOXIDIZE_PROXMOX_INSECURE";
const POOL_SNAPSHOT: &str = "MOXIDIZE_PROXMOX_SNAPSHOT";
const POOL_AGENT_TIMEOUT: &str = "MOXIDIZE_PROXMOX_AGENT_TIMEOUT";
const POOL_MAX_LEASE: &str = "MOXIDIZE_PROXMOX_MAX_LEASE";
const POOL_MAX_VMS: &str = "MOXIDIZE_PROXMOX_MAX_VMS";

/// Characters a node or snapshot name may use: they go into URL paths.
/// It must start with a letter or digit, so `.` and `..` are not names.
fn is_plain_name(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// `600`, `600s`, `10m` or `1h`; more than zero.
fn parse_duration_secs(name: &str, raw: &str, errors: &mut Vec<String>) -> Option<Duration> {
    let t = raw.trim().to_ascii_lowercase();
    let (digits, unit) = match t.chars().last() {
        Some('s') => (&t[..t.len() - 1], 1),
        Some('m') => (&t[..t.len() - 1], 60),
        Some('h') => (&t[..t.len() - 1], 3600),
        _ => (t.as_str(), 1),
    };
    match digits.parse::<u64>() {
        Ok(n) if n > 0 => Some(Duration::from_secs(n.saturating_mul(unit))),
        _ => {
            errors.push(format!(
                "{name} '{raw}' is not a duration in seconds greater than zero (e.g. 600, 10m)"
            ));
            None
        }
    }
}

/// `vmid:hostname,vmid:hostname`. A vmid or a hostname may appear once.
fn parse_pool_vms(raw: &str, errors: &mut Vec<String>) -> Vec<PoolVm> {
    let mut vms: Vec<PoolVm> = Vec::new();
    for pair in parse_csv(raw) {
        let Some((id, host)) = pair.split_once(':') else {
            errors.push(format!("{POOL_VMS}: '{pair}' is not vmid:agent-hostname"));
            continue;
        };
        let (id, host) = (id.trim(), host.trim());
        let vmid = match id.parse::<u32>() {
            Ok(v) if v >= 100 => v,
            _ => {
                errors.push(format!(
                    "{POOL_VMS}: '{id}' in '{pair}' is not a VM id (an integer of 100 or more)"
                ));
                continue;
            }
        };
        if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c == ':') {
            errors.push(format!(
                "{POOL_VMS}: '{pair}' needs an agent hostname after the ':'"
            ));
            continue;
        }
        if vms.iter().any(|v| v.vmid == vmid) {
            errors.push(format!("{POOL_VMS}: VM id {vmid} is listed twice"));
            continue;
        }
        if vms.iter().any(|v| v.hostname.eq_ignore_ascii_case(host)) {
            errors.push(format!(
                "{POOL_VMS}: agent hostname '{host}' is listed twice"
            ));
            continue;
        }
        vms.push(PoolVm {
            vmid,
            hostname: host.to_string(),
        });
    }
    vms
}

/// The VM pool settings, or `None` when the pool is not configured. A partial
/// configuration is an error, never a silently disabled pool.
fn vm_pool_config(
    get: &dyn Fn(&str) -> Option<String>,
    errors: &mut Vec<String>,
) -> Option<VmPoolConfig> {
    let val = |k: &str| {
        get(k)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let required = [
        POOL_URL,
        POOL_TOKEN_ID,
        POOL_TOKEN_SECRET,
        POOL_NODE,
        POOL_VMS,
    ];
    let optional = [
        POOL_CA_FILE,
        POOL_INSECURE,
        POOL_SNAPSHOT,
        POOL_AGENT_TIMEOUT,
        POOL_MAX_LEASE,
        POOL_MAX_VMS,
    ];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|k| val(k).is_none())
        .collect();
    if missing.len() == required.len() {
        for k in optional {
            if val(k).is_some() {
                errors.push(format!(
                    "{k} is set but the VM pool is not configured (set {})",
                    required.join(", ")
                ));
            }
        }
        return None;
    }
    if !missing.is_empty() {
        errors.push(format!(
            "The VM pool is partially configured: {} missing",
            missing.join(", ")
        ));
        return None;
    }
    let before = errors.len();

    let raw_url = val(POOL_URL).unwrap_or_default();
    let url = match reqwest::Url::parse(&raw_url) {
        Ok(u) if u.scheme() == "https" && u.host_str().is_some() => {
            if (u.path() != "/" && !u.path().is_empty()) || u.query().is_some() {
                errors.push(format!(
                    "{POOL_URL} '{raw_url}' must be https://host[:port] with no path"
                ));
            }
            let host = u.host_str().unwrap_or_default();
            match u.port() {
                Some(p) => format!("https://{host}:{p}"),
                None => format!("https://{host}"),
            }
        }
        _ => {
            errors.push(format!(
                "{POOL_URL} '{raw_url}' must be https://host[:port]"
            ));
            String::new()
        }
    };
    // Neither credential is echoed in an error.
    let token_id = val(POOL_TOKEN_ID).unwrap_or_default();
    if !(token_id.contains('@') && token_id.contains('!'))
        || token_id
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '=')
    {
        errors.push(format!(
            "{POOL_TOKEN_ID} must look like user@realm!tokenname (value not shown)"
        ));
    }
    let token_secret = val(POOL_TOKEN_SECRET).unwrap_or_default();
    if token_secret
        .chars()
        .any(|c| c.is_whitespace() || c.is_control())
    {
        errors.push(format!(
            "{POOL_TOKEN_SECRET} must not contain spaces or control characters (value not shown)"
        ));
    }
    let node = val(POOL_NODE).unwrap_or_default();
    if !is_plain_name(&node) {
        errors.push(format!(
            "{POOL_NODE} '{node}' must start with a letter or digit and only use letters, digits, '-', '_' and '.'"
        ));
    }
    let vms = parse_pool_vms(&val(POOL_VMS).unwrap_or_default(), errors);
    if vms.is_empty() && errors.len() == before {
        errors.push(format!("{POOL_VMS} lists no VM"));
    }
    let insecure = val(POOL_INSECURE)
        .map(|raw| parse_bool(POOL_INSECURE, &raw, errors))
        .unwrap_or(false);
    let tls = match (val(POOL_CA_FILE), insecure) {
        (Some(_), true) => {
            errors.push(format!("Set {POOL_CA_FILE} or {POOL_INSECURE}, not both"));
            PoolTls::System
        }
        (Some(ca), false) => PoolTls::CaFile(existing_file(POOL_CA_FILE, &ca, errors)),
        (None, true) => PoolTls::Insecure,
        (None, false) => PoolTls::System,
    };
    let snapshot = val(POOL_SNAPSHOT).unwrap_or_else(|| "Init".to_string());
    if !is_plain_name(&snapshot) {
        errors.push(format!(
            "{POOL_SNAPSHOT} '{snapshot}' must start with a letter or digit and only use letters, digits, '-', '_' and '.'"
        ));
    }
    let agent_timeout = match val(POOL_AGENT_TIMEOUT) {
        Some(raw) => parse_duration_secs(POOL_AGENT_TIMEOUT, &raw, errors)
            .unwrap_or(Duration::from_secs(600)),
        None => Duration::from_secs(600),
    };
    let max_lease = match val(POOL_MAX_LEASE) {
        // `0`, `0s`, `0m`, `0h`: no limit.
        Some(raw)
            if raw
                .trim_end_matches(['s', 'm', 'h', 'S', 'M', 'H'])
                .parse::<u64>()
                .is_ok_and(|n| n == 0) =>
        {
            None
        }
        Some(raw) => parse_duration_secs(POOL_MAX_LEASE, &raw, errors),
        None => Some(Duration::from_secs(4 * 3600)),
    };
    let max_vms = match val(POOL_MAX_VMS) {
        None => None,
        Some(raw) => match raw.trim().parse::<usize>() {
            // `0` means no limit, like MAX_LEASE.
            Ok(0) => None,
            Ok(n) => Some(n),
            Err(_) => {
                errors.push(format!(
                    "{POOL_MAX_VMS} '{raw}' is not a number of VMs (e.g. 4; 0 means no limit)"
                ));
                None
            }
        },
    };
    if errors.len() != before {
        return None;
    }
    Some(VmPoolConfig {
        url,
        token_id: Secret::new(token_id),
        token_secret: Secret::new(token_secret),
        node,
        tls,
        vms,
        snapshot,
        agent_timeout,
        max_lease,
        max_vms,
    })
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
    /// Seconds a run may stay `Running` before the server aborts it (0 = never).
    pub run_timeout_secs: u64,
    /// The VM pool for `requires_fresh_machine` scenes, when configured.
    pub vm_pool: Option<VmPoolConfig>,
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

/// True when `url` names only a host (and port): no credentials, path, query or
/// fragment. Credentials or a path in a target are how a private address gets written
/// so that a naive check reads a different host.
pub(crate) fn is_plain_target(url: &reqwest::Url) -> bool {
    url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none()
}

/// `MOXIDIZE_PROXY_ALLOWED_TARGETS`: `host` or `host:port` entries (a leading
/// `http(s)://` and a trailing `/` are tolerated). Each is kept lowercased as written,
/// the form the proxy compares a target with; an entry that could never match is an
/// error instead of silently doing nothing.
fn parse_allowed_targets(raw: &str, errors: &mut Vec<String>) -> Vec<String> {
    let mut entries = Vec::new();
    for entry in parse_csv(raw) {
        let bare = ["http://", "https://"]
            .iter()
            .find_map(|scheme| entry.strip_prefix(scheme))
            .unwrap_or(&entry)
            .trim_end_matches('/');
        let plain =
            reqwest::Url::parse(&format!("https://{bare}")).is_ok_and(|url| is_plain_target(&url));
        if plain {
            entries.push(bare.to_ascii_lowercase());
        } else {
            errors.push(format!(
                "MOXIDIZE_PROXY_ALLOWED_TARGETS entry '{entry}' must be host or host:port"
            ));
        }
    }
    entries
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
            proxy.allowed_targets = parse_allowed_targets(&raw, &mut errors);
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
                if n == 0 {
                    // A limit of 0 would refuse every request that has a body.
                    errors.push(format!(
                        "MOXIDIZE_PROXY_MAX_BODY_BYTES '{raw}' must be at least 1"
                    ));
                } else {
                    proxy.max_body_bytes = n;
                }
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

        let run_timeout_secs = match get("MOXIDIZE_RUN_TIMEOUT_SECS") {
            Some(raw) => parse_usize("MOXIDIZE_RUN_TIMEOUT_SECS", &raw, &mut errors)
                .unwrap_or(6 * 3600) as u64,
            None => 6 * 3600,
        };

        let vm_pool = vm_pool_config(get, &mut errors);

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
            run_timeout_secs,
            vm_pool,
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
        assert_eq!(d.run_timeout_secs, 6 * 3600);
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
    fn allowed_targets_are_kept_as_host_and_port() {
        let cfg = ServerConfig::from_lookup(&lookup(&[(
            "MOXIDIZE_PROXY_ALLOWED_TARGETS",
            "https://Lab.Local:443/, 10.1.2.3:29080, [fd00::1]:8443",
        )]))
        .unwrap();

        assert_eq!(
            cfg.proxy.allowed_targets,
            vec!["lab.local:443", "10.1.2.3:29080", "[fd00::1]:8443"]
        );
    }

    #[test]
    fn an_allowed_target_that_could_never_match_is_refused() {
        let err = ServerConfig::from_lookup(&lookup(&[(
            "MOXIDIZE_PROXY_ALLOWED_TARGETS",
            "10.1.2.3:29080/api, user@host, ftp://x",
        )]))
        .unwrap_err();

        assert_eq!(
            err.matches("MOXIDIZE_PROXY_ALLOWED_TARGETS").count(),
            3,
            "{err}"
        );
    }

    #[test]
    fn a_zero_body_limit_is_refused() {
        let err = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXY_MAX_BODY_BYTES", "0")]))
            .unwrap_err();

        assert!(err.contains("MOXIDIZE_PROXY_MAX_BODY_BYTES"), "{err}");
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

    const POOL_SECRET: &str = "0c0ffee0-aaaa-bbbb-cccc-1234567890ab";
    const POOL_TOKEN: &str = "automation@pve!moxidize";

    fn pool_env<'a>(extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut v = vec![
            ("MOXIDIZE_PROXMOX_URL", "https://hv.lab.example:8006/"),
            ("MOXIDIZE_PROXMOX_TOKEN_ID", POOL_TOKEN),
            ("MOXIDIZE_PROXMOX_TOKEN_SECRET", POOL_SECRET),
            ("MOXIDIZE_PROXMOX_NODE", "node-1"),
            ("MOXIDIZE_PROXMOX_VMS", "3001:WIN-A, 3002:linux-b"),
        ];
        for (k, val) in extra {
            v.retain(|(key, _)| key != k);
            v.push((k, val));
        }
        v
    }

    #[test]
    fn no_pool_without_its_settings() {
        let cfg = ServerConfig::from_lookup(&lookup(&[])).unwrap();
        assert!(cfg.vm_pool.is_none());
        // An empty value (`KEY=` in an env file) counts as unset.
        let cfg = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXMOX_URL", " ")])).unwrap();
        assert!(cfg.vm_pool.is_none());
    }

    #[test]
    fn pool_settings_are_read_with_defaults() {
        let cfg = ServerConfig::from_lookup(&lookup(&pool_env(&[]))).unwrap();
        let p = cfg.vm_pool.expect("pool configured");
        assert_eq!(p.url, "https://hv.lab.example:8006");
        assert_eq!(p.node, "node-1");
        assert_eq!(p.token_id.expose(), POOL_TOKEN);
        assert_eq!(p.token_secret.expose(), POOL_SECRET);
        assert_eq!(
            p.vms,
            vec![
                PoolVm {
                    vmid: 3001,
                    hostname: "WIN-A".into()
                },
                PoolVm {
                    vmid: 3002,
                    hostname: "linux-b".into()
                }
            ]
        );
        assert_eq!(p.snapshot, "Init");
        assert_eq!(p.agent_timeout, Duration::from_secs(600));
        assert_eq!(p.max_lease, Some(Duration::from_secs(4 * 3600)));
        assert_eq!(p.tls, PoolTls::System);
        assert_eq!(p.vm_for_hostname("win-a").map(|v| v.vmid), Some(3001));
        assert!(p.is_pool_hostname("LINUX-B"));
        assert!(!p.is_pool_hostname("other"));

        let ca = temp_file("pool-ca");
        let p = ServerConfig::from_lookup(&lookup(&pool_env(&[
            ("MOXIDIZE_PROXMOX_CA_FILE", &ca),
            ("MOXIDIZE_PROXMOX_SNAPSHOT", "clean_v2"),
            ("MOXIDIZE_PROXMOX_AGENT_TIMEOUT", "15m"),
            ("MOXIDIZE_PROXMOX_MAX_LEASE", "0"),
        ])))
        .unwrap()
        .vm_pool
        .unwrap();
        assert_eq!(p.tls, PoolTls::CaFile(ca.into()));
        assert_eq!(p.snapshot, "clean_v2");
        assert_eq!(p.agent_timeout, Duration::from_secs(900));
        assert_eq!(p.max_lease, None);

        let p =
            ServerConfig::from_lookup(&lookup(&pool_env(&[("MOXIDIZE_PROXMOX_INSECURE", "true")])))
                .unwrap()
                .vm_pool
                .unwrap();
        assert_eq!(p.tls, PoolTls::Insecure);
    }

    #[test]
    fn a_zero_maximum_lease_in_any_unit_means_no_limit() {
        for zero in ["0", " 0", "0s", "0m", "0h"] {
            let p = ServerConfig::from_lookup(&lookup(&pool_env(&[(
                "MOXIDIZE_PROXMOX_MAX_LEASE",
                zero,
            )])))
            .unwrap()
            .vm_pool
            .unwrap();
            assert_eq!(p.max_lease, None, "{zero:?}");
        }
        let p =
            ServerConfig::from_lookup(&lookup(&pool_env(&[("MOXIDIZE_PROXMOX_MAX_LEASE", "90m")])))
                .unwrap()
                .vm_pool
                .unwrap();
        assert_eq!(p.max_lease, Some(Duration::from_secs(5400)));
    }

    #[test]
    fn max_vms_is_a_count_zero_or_absent_means_no_limit() {
        let max = |v: &str| {
            ServerConfig::from_lookup(&lookup(&pool_env(&[("MOXIDIZE_PROXMOX_MAX_VMS", v)])))
                .unwrap()
                .vm_pool
                .unwrap()
                .max_vms
        };
        assert_eq!(max("4"), Some(4));
        assert_eq!(max(" 2 "), Some(2));
        assert_eq!(max("0"), None);
        let p = ServerConfig::from_lookup(&lookup(&pool_env(&[])))
            .unwrap()
            .vm_pool
            .unwrap();
        assert_eq!(p.max_vms, None);
        let err =
            ServerConfig::from_lookup(&lookup(&pool_env(&[("MOXIDIZE_PROXMOX_MAX_VMS", "many")])))
                .unwrap_err()
                .to_string();
        assert!(err.contains("MOXIDIZE_PROXMOX_MAX_VMS"), "{err}");
    }

    #[test]
    fn a_partial_pool_configuration_is_an_error() {
        let err = ServerConfig::from_lookup(&lookup(&[
            ("MOXIDIZE_PROXMOX_URL", "https://hv:8006"),
            ("MOXIDIZE_PROXMOX_NODE", "n"),
        ]))
        .unwrap_err();
        assert!(err.contains("partially configured"), "{err}");
        for k in [
            "MOXIDIZE_PROXMOX_TOKEN_ID",
            "MOXIDIZE_PROXMOX_TOKEN_SECRET",
            "MOXIDIZE_PROXMOX_VMS",
        ] {
            assert!(err.contains(k), "{k} missing in {err}");
        }
        let orphan = ServerConfig::from_lookup(&lookup(&[("MOXIDIZE_PROXMOX_SNAPSHOT", "Init")]))
            .unwrap_err();
        assert!(orphan.contains("not configured"), "{orphan}");
    }

    #[test]
    fn bad_pool_values_are_all_reported() {
        let err = ServerConfig::from_lookup(&lookup(&pool_env(&[
            ("MOXIDIZE_PROXMOX_URL", "http://hv:8006"),
            ("MOXIDIZE_PROXMOX_NODE", "node/../x"),
            ("MOXIDIZE_PROXMOX_SNAPSHOT", "a b"),
            ("MOXIDIZE_PROXMOX_AGENT_TIMEOUT", "0"),
            ("MOXIDIZE_PROXMOX_MAX_LEASE", "soon"),
        ])))
        .unwrap_err();
        for k in [
            "MOXIDIZE_PROXMOX_MAX_LEASE",
            "MOXIDIZE_PROXMOX_URL",
            "MOXIDIZE_PROXMOX_NODE",
            "MOXIDIZE_PROXMOX_SNAPSHOT",
            "MOXIDIZE_PROXMOX_AGENT_TIMEOUT",
        ] {
            assert!(err.contains(k), "{k} missing in {err}");
        }
        for dots in [".", "..", ".hidden"] {
            let err = ServerConfig::from_lookup(&lookup(&pool_env(&[
                ("MOXIDIZE_PROXMOX_NODE", dots),
                ("MOXIDIZE_PROXMOX_SNAPSHOT", dots),
            ])))
            .unwrap_err();
            assert!(
                err.contains("MOXIDIZE_PROXMOX_NODE") && err.contains("MOXIDIZE_PROXMOX_SNAPSHOT"),
                "{dots}: {err}"
            );
        }
        let both = ServerConfig::from_lookup(&lookup(&pool_env(&[
            ("MOXIDIZE_PROXMOX_CA_FILE", "/nonexistent/ca.pem"),
            ("MOXIDIZE_PROXMOX_INSECURE", "yes"),
        ])))
        .unwrap_err();
        assert!(both.contains("not both"), "{both}");
    }

    #[test]
    fn the_vm_allowlist_is_validated() {
        for (bad, expected) in [
            ("3001", "not vmid:agent-hostname"),
            ("abc:host", "not a VM id"),
            ("42:host", "not a VM id"),
            ("3001:", "needs an agent hostname"),
            ("3001:a,3001:b", "listed twice"),
            ("3001:host,3002:HOST", "listed twice"),
            (" , ", "lists no VM"),
        ] {
            let err =
                ServerConfig::from_lookup(&lookup(&pool_env(&[("MOXIDIZE_PROXMOX_VMS", bad)])))
                    .unwrap_err();
            assert!(err.contains(expected), "{bad}: {err}");
        }
    }

    #[test]
    fn pool_credentials_never_show_in_errors_or_debug_output() {
        let cfg = ServerConfig::from_lookup(&lookup(&pool_env(&[]))).unwrap();
        let dump = format!("{cfg:?}");
        assert!(!dump.contains(POOL_SECRET), "{dump}");
        assert!(!dump.contains(POOL_TOKEN), "{dump}");
        assert!(dump.contains("Secret(***)"));

        let bad_secret = "has space secret-value";
        let bad_token = "no-realm-token";
        let err = ServerConfig::from_lookup(&lookup(&pool_env(&[
            ("MOXIDIZE_PROXMOX_TOKEN_ID", bad_token),
            ("MOXIDIZE_PROXMOX_TOKEN_SECRET", bad_secret),
        ])))
        .unwrap_err();
        assert!(err.contains("MOXIDIZE_PROXMOX_TOKEN_ID"), "{err}");
        assert!(err.contains("MOXIDIZE_PROXMOX_TOKEN_SECRET"), "{err}");
        assert!(
            !err.contains(bad_secret) && !err.contains(bad_token),
            "{err}"
        );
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
