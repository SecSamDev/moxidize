//! The Proxmox VE API client behind the VM pool.
//!
//! It authenticates with an API token (`Authorization: PVEAPIToken=<id>=<secret>`),
//! ignores any environment proxy and refuses every VM id outside the allowlist, so a
//! typo in a scenario or a bug elsewhere can never stop or roll back another VM.
//! Neither the token nor a task id (which embeds the token id) is ever put in a log
//! line or an error.

use std::{collections::BTreeSet, time::Duration};

use async_trait::async_trait;
use reqwest::{header::AUTHORIZATION, Method};

use super::{BackendError, VmBackend};
use crate::config::{PoolTls, Secret, VmPoolConfig};

/// How long one HTTP request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// How often a hypervisor task (stop, rollback, start) is polled.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

pub struct ProxmoxClient {
    base: reqwest::Url,
    node: String,
    token_id: Secret,
    token_secret: Secret,
    allowed: BTreeSet<u32>,
    http: reqwest::Client,
    poll_interval: Duration,
    task_timeout: Duration,
}

impl std::fmt::Debug for ProxmoxClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxmoxClient")
            .field("base", &self.base.as_str())
            .field("node", &self.node)
            .field("allowed", &self.allowed)
            .finish_non_exhaustive()
    }
}

impl ProxmoxClient {
    /// The client for the configured pool: certificate check as configured, no proxy.
    pub fn from_config(cfg: &VmPoolConfig) -> Result<Self, String> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(REQUEST_TIMEOUT);
        match &cfg.tls {
            PoolTls::System => {}
            PoolTls::Insecure => builder = builder.danger_accept_invalid_certs(true),
            PoolTls::CaFile(path) => {
                let pem = std::fs::read(path).map_err(|e| {
                    format!(
                        "cannot read MOXIDIZE_PROXMOX_CA_FILE '{}': {e}",
                        path.display()
                    )
                })?;
                let mut added = 0;
                for der in rustls_pemfile::certs(&mut pem.as_slice()) {
                    let der =
                        der.map_err(|e| format!("MOXIDIZE_PROXMOX_CA_FILE is not valid PEM: {e}"))?;
                    let cert = reqwest::Certificate::from_der(der.as_ref()).map_err(|e| {
                        format!("MOXIDIZE_PROXMOX_CA_FILE has an invalid certificate: {e}")
                    })?;
                    builder = builder.add_root_certificate(cert);
                    added += 1;
                }
                if added == 0 {
                    return Err(format!(
                        "MOXIDIZE_PROXMOX_CA_FILE '{}' has no certificate",
                        path.display()
                    ));
                }
                // Only that CA: the hypervisor's certificate is private.
                builder = builder.tls_built_in_root_certs(false);
            }
        }
        let http = builder
            .build()
            .map_err(|e| format!("cannot build the hypervisor HTTP client: {e}"))?;
        Self::new(
            &cfg.url,
            &cfg.node,
            cfg.token_id.clone(),
            cfg.token_secret.clone(),
            cfg.vms.iter().map(|vm| vm.vmid),
            http,
        )
        .map(|c| c.with_polling(POLL_INTERVAL, cfg.agent_timeout))
    }

    /// A client for `base` (`scheme://host[:port]`) with a ready HTTP client.
    pub fn new(
        base: &str,
        node: &str,
        token_id: Secret,
        token_secret: Secret,
        allowed: impl IntoIterator<Item = u32>,
        http: reqwest::Client,
    ) -> Result<Self, String> {
        let base = reqwest::Url::parse(base)
            .map_err(|e| format!("invalid hypervisor URL '{base}': {e}"))?;
        if base.cannot_be_a_base() {
            return Err(format!("invalid hypervisor URL '{base}'"));
        }
        Ok(Self {
            base,
            node: node.to_string(),
            token_id,
            token_secret,
            allowed: allowed.into_iter().collect(),
            http,
            poll_interval: POLL_INTERVAL,
            task_timeout: Duration::from_secs(600),
        })
    }

    /// How often tasks are polled and how long one may run.
    pub fn with_polling(mut self, interval: Duration, timeout: Duration) -> Self {
        self.poll_interval = interval;
        self.task_timeout = timeout;
        self
    }

    fn auth_header(&self) -> String {
        format!(
            "PVEAPIToken={}={}",
            self.token_id.expose(),
            self.token_secret.expose()
        )
    }

    /// `text` with both credentials replaced: hypervisor messages are passed on.
    fn scrub(&self, text: &str) -> String {
        let mut out = text.to_string();
        for secret in [self.token_secret.expose(), self.token_id.expose()] {
            if !secret.is_empty() {
                out = out.replace(secret, "***");
            }
        }
        out
    }

    fn err(&self, msg: String) -> BackendError {
        BackendError(self.scrub(&msg))
    }

    fn ensure_allowed(&self, vmid: u32) -> Result<(), BackendError> {
        if self.allowed.contains(&vmid) {
            Ok(())
        } else {
            Err(BackendError(format!(
                "refusing to touch VM {vmid}: it is not in MOXIDIZE_PROXMOX_VMS"
            )))
        }
    }

    fn url(&self, segments: &[&str]) -> reqwest::Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.clear().extend(["api2", "json"]).extend(segments);
        }
        url
    }

    /// One API call; returns the `data` member of the answer.
    async fn call(
        &self,
        method: Method,
        segments: &[&str],
        what: &str,
    ) -> Result<serde_json::Value, BackendError> {
        let resp = self
            .http
            .request(method, self.url(segments))
            .header(AUTHORIZATION, self.auth_header())
            .send()
            .await
            // The URL can hold a task id, which embeds the token id.
            .map_err(|e| {
                self.err(format!(
                    "{what}: request failed: {}",
                    chain(e.without_url())
                ))
            })?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        let json: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        if !status.is_success() {
            let detail = json
                .get("message")
                .and_then(|m| m.as_str())
                .map(|m| m.trim().to_string())
                .or_else(|| {
                    json.get("errors")
                        .filter(|e| !e.is_null())
                        .map(|e| e.to_string())
                })
                .unwrap_or_else(|| body.chars().take(200).collect::<String>());
            let msg = match status.as_u16() {
                401 => format!(
                    "{what}: the hypervisor rejected the API token (HTTP 401); check MOXIDIZE_PROXMOX_TOKEN_ID and MOXIDIZE_PROXMOX_TOKEN_SECRET"
                ),
                403 => format!("{what}: permission denied (HTTP 403): {detail}"),
                code => format!("{what}: HTTP {code}: {detail}"),
            };
            return Err(self.err(msg));
        }
        Ok(json.get("data").cloned().unwrap_or_default())
    }

    async fn vm_status(&self, vmid: u32) -> Result<String, BackendError> {
        let id = vmid.to_string();
        let what = format!("status of VM {vmid}");
        let data = self
            .call(
                Method::GET,
                &["nodes", &self.node, "qemu", &id, "status", "current"],
                &what,
            )
            .await?;
        data.get("status")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .ok_or_else(|| BackendError(format!("{what}: the answer has no status")))
    }

    /// Starts a task with a POST and waits until it has ended well.
    async fn run_task(&self, vmid: u32, segments: &[&str], what: &str) -> Result<(), BackendError> {
        let data = self.call(Method::POST, segments, what).await?;
        let Some(upid) = data.as_str().map(str::to_string) else {
            return Err(BackendError(format!(
                "{what}: the hypervisor returned no task id"
            )));
        };
        let started = std::time::Instant::now();
        loop {
            let task = self
                .call(
                    Method::GET,
                    &["nodes", &self.node, "tasks", &upid, "status"],
                    what,
                )
                .await?;
            if task.get("status").and_then(|s| s.as_str()) == Some("stopped") {
                let exit = task
                    .get("exitstatus")
                    .and_then(|s| s.as_str())
                    .unwrap_or("unknown");
                if exit == "OK" {
                    return Ok(());
                }
                if exit.starts_with("WARNINGS") {
                    log::warn!("VM pool: {what} of VM {vmid} ended with {exit}");
                    return Ok(());
                }
                return Err(self.err(format!("{what} failed: {exit}")));
            }
            if started.elapsed() >= self.task_timeout {
                return Err(BackendError(format!(
                    "{what} did not finish within {} s",
                    self.task_timeout.as_secs()
                )));
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }

    async fn stop_if_running(&self, vmid: u32) -> Result<(), BackendError> {
        if self.vm_status(vmid).await? == "stopped" {
            return Ok(());
        }
        let id = vmid.to_string();
        self.run_task(
            vmid,
            &["nodes", &self.node, "qemu", &id, "status", "stop"],
            &format!("stop of VM {vmid}"),
        )
        .await
    }
}

/// An error and its causes (a TLS or connection problem is only in the causes).
fn chain(e: reqwest::Error) -> String {
    let mut out = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

#[async_trait]
impl VmBackend for ProxmoxClient {
    async fn reset_and_start(&self, vmid: u32, snapshot: &str) -> Result<(), BackendError> {
        self.ensure_allowed(vmid)?;
        let id = vmid.to_string();
        self.stop_if_running(vmid).await?;
        self.run_task(
            vmid,
            &[
                "nodes", &self.node, "qemu", &id, "snapshot", snapshot, "rollback",
            ],
            &format!("rollback of VM {vmid} to snapshot '{snapshot}'"),
        )
        .await?;
        self.run_task(
            vmid,
            &["nodes", &self.node, "qemu", &id, "status", "start"],
            &format!("start of VM {vmid}"),
        )
        .await?;
        log::info!("VM pool: VM {vmid} rolled back to '{snapshot}' and started");
        Ok(())
    }

    async fn stop(&self, vmid: u32) -> Result<(), BackendError> {
        self.ensure_allowed(vmid)?;
        self.stop_if_running(vmid).await?;
        log::info!("VM pool: VM {vmid} stopped");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const TOKEN_ID: &str = "automation@pve!moxidize";
    const SECRET: &str = "11111111-2222-3333-4444-555555555555";
    const UPID_PREFIX: &str = "UPID:node-1:000A1B2C:0F0F0F0F:65000000";

    /// One request as the fake hypervisor saw it.
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        auth: String,
    }

    type Handler = dyn Fn(&str, &str) -> (u16, String) + Send + Sync;

    /// A minimal HTTP/1.1 server on 127.0.0.1 that records every request in order and
    /// answers from `handler(method, path)`. One request per connection.
    async fn fake_hypervisor(handler: Arc<Handler>) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let handler = handler.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let mut lines = head.lines();
                    let mut first = lines.next().unwrap_or_default().split(' ');
                    let method = first.next().unwrap_or_default().to_string();
                    let path = first.next().unwrap_or_default().to_string();
                    let auth = lines
                        .filter_map(|l| l.split_once(':'))
                        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                        .map(|(_, v)| v.trim().to_string())
                        .unwrap_or_default();
                    log.lock().unwrap().push(Seen {
                        method: method.clone(),
                        path: path.clone(),
                        auth,
                    });
                    let (code, body) = handler(&method, &path);
                    let resp = format!(
                        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn client(base: &str) -> ProxmoxClient {
        ProxmoxClient::new(
            base,
            "node-1",
            Secret::new(TOKEN_ID),
            Secret::new(SECRET),
            [3001, 3002],
            reqwest::Client::builder().no_proxy().build().unwrap(),
        )
        .unwrap()
        .with_polling(Duration::from_millis(5), Duration::from_secs(5))
    }

    fn upid(kind: &str) -> String {
        format!("{UPID_PREFIX}:{kind}:3001:{TOKEN_ID}:")
    }

    fn ok(data: serde_json::Value) -> (u16, String) {
        (200, serde_json::json!({ "data": data }).to_string())
    }

    /// A VM that is running; every task needs one poll before it ends with `exit`.
    fn running_vm(exit: &'static str) -> Arc<Handler> {
        let polls = Arc::new(AtomicUsize::new(0));
        Arc::new(move |method: &str, path: &str| {
            let p = path;
            match method {
                "GET" if p.ends_with("/status/current") => {
                    ok(serde_json::json!({"status": "running", "vmid": 3001}))
                }
                "POST" if p.ends_with("/status/stop") => ok(upid("qmstop").into()),
                "POST" if p.ends_with("/rollback") => ok(upid("qmrollback").into()),
                "POST" if p.ends_with("/status/start") => ok(upid("qmstart").into()),
                "GET" if p.contains("/tasks/") => {
                    if polls.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                        ok(serde_json::json!({"status": "running"}))
                    } else {
                        let exit = if p.contains("qmrollback") { exit } else { "OK" };
                        ok(serde_json::json!({"status": "stopped", "exitstatus": exit}))
                    }
                }
                _ => (404, "{\"data\":null}".into()),
            }
        })
    }

    /// The order of the non-polling calls.
    fn steps(seen: &[Seen]) -> Vec<String> {
        seen.iter()
            .filter(|s| !s.path.contains("/tasks/"))
            .map(|s| format!("{} {}", s.method, s.path))
            .collect()
    }

    #[tokio::test]
    async fn reset_stops_rolls_back_waits_and_starts_in_that_order() {
        let (base, seen) = fake_hypervisor(running_vm("OK")).await;
        client(&base).reset_and_start(3001, "Init").await.unwrap();
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            steps(&seen),
            vec![
                "GET /api2/json/nodes/node-1/qemu/3001/status/current",
                "POST /api2/json/nodes/node-1/qemu/3001/status/stop",
                "POST /api2/json/nodes/node-1/qemu/3001/snapshot/Init/rollback",
                "POST /api2/json/nodes/node-1/qemu/3001/status/start",
            ]
        );
        // Each task is polled until it has stopped, before the next step starts.
        let order: Vec<&str> = seen
            .iter()
            .map(|s| {
                if s.path.contains("/tasks/") {
                    if s.path.contains("qmrollback") {
                        "poll-rollback"
                    } else if s.path.contains("qmstop") {
                        "poll-stop"
                    } else {
                        "poll-start"
                    }
                } else if s.path.ends_with("rollback") {
                    "rollback"
                } else if s.path.ends_with("stop") {
                    "stop"
                } else if s.path.ends_with("start") {
                    "start"
                } else {
                    "status"
                }
            })
            .collect();
        assert_eq!(
            order,
            vec![
                "status",
                "stop",
                "poll-stop",
                "poll-stop",
                "rollback",
                "poll-rollback",
                "poll-rollback",
                "start",
                "poll-start",
                "poll-start"
            ]
        );
        for s in &seen {
            assert_eq!(s.auth, format!("PVEAPIToken={TOKEN_ID}={SECRET}"), "{s:?}");
        }
    }

    #[tokio::test]
    async fn a_stopped_vm_is_not_stopped_again() {
        let handler: Arc<Handler> = Arc::new(|method: &str, path: &str| match method {
            "GET" if path.ends_with("/status/current") => {
                ok(serde_json::json!({"status": "stopped"}))
            }
            "GET" => ok(serde_json::json!({"status": "stopped", "exitstatus": "OK"})),
            "POST" => ok(upid("qmtask").into()),
            _ => (404, String::new()),
        });
        let (base, seen) = fake_hypervisor(handler).await;
        let c = client(&base);
        c.reset_and_start(3002, "Init").await.unwrap();
        c.stop(3002).await.unwrap();
        let seen = seen.lock().unwrap().clone();
        assert!(
            !seen.iter().any(|s| s.path.ends_with("/status/stop")),
            "{seen:?}"
        );
    }

    #[tokio::test]
    async fn stop_stops_a_running_vm() {
        let (base, seen) = fake_hypervisor(running_vm("OK")).await;
        client(&base).stop(3001).await.unwrap();
        assert_eq!(
            steps(&seen.lock().unwrap()),
            vec![
                "GET /api2/json/nodes/node-1/qemu/3001/status/current",
                "POST /api2/json/nodes/node-1/qemu/3001/status/stop",
            ]
        );
    }

    #[tokio::test]
    async fn a_vm_outside_the_allowlist_is_never_contacted() {
        let (base, seen) = fake_hypervisor(running_vm("OK")).await;
        let c = client(&base);
        let err = c.reset_and_start(117, "Init").await.unwrap_err();
        assert!(err.0.contains("not in MOXIDIZE_PROXMOX_VMS"), "{err}");
        let err = c.stop(117).await.unwrap_err();
        assert!(err.0.contains("117"), "{err}");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_rollback_task_is_an_error_and_nothing_is_started() {
        let (base, seen) = fake_hypervisor(running_vm("snapshot 'Init' does not exist")).await;
        let err = client(&base)
            .reset_and_start(3001, "Init")
            .await
            .unwrap_err();
        assert!(err.0.contains("rollback of VM 3001"), "{err}");
        assert!(err.0.contains("does not exist"), "{err}");
        assert!(!seen
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.path.ends_with("/status/start")));
    }

    #[tokio::test]
    async fn http_errors_are_mapped_without_leaking_the_token() {
        let handler: Arc<Handler> = Arc::new(|_: &str, path: &str| {
            if path.contains("3001") {
                (401, "{\"data\":null}".into())
            } else {
                (
                    500,
                    format!(
                        "{{\"data\":null,\"message\":\"user {TOKEN_ID} secret {SECRET} broke\"}}"
                    ),
                )
            }
        });
        let (base, _) = fake_hypervisor(handler).await;
        let c = client(&base);
        let unauthorized = c.reset_and_start(3001, "Init").await.unwrap_err();
        assert!(unauthorized.0.contains("HTTP 401"), "{unauthorized}");
        assert!(unauthorized.0.contains("MOXIDIZE_PROXMOX_TOKEN_ID"));
        let server = c.stop(3002).await.unwrap_err();
        assert!(server.0.contains("HTTP 500"), "{server}");
        for e in [&unauthorized, &server] {
            assert!(!e.0.contains(SECRET) && !e.0.contains(TOKEN_ID), "{e}");
        }
        assert!(!format!("{c:?}").contains(SECRET));
        assert!(!format!("{c:?}").contains(TOKEN_ID));
    }

    #[tokio::test]
    async fn an_unreachable_hypervisor_is_an_error_without_the_task_url() {
        // Bind and drop: nothing listens there any more.
        let addr = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap()
        };
        let err = client(&format!("http://{addr}"))
            .stop(3001)
            .await
            .unwrap_err();
        assert!(err.0.contains("request failed"), "{err}");
        assert!(!err.0.contains(TOKEN_ID));
    }

    #[tokio::test]
    async fn a_task_that_never_ends_times_out() {
        let handler: Arc<Handler> = Arc::new(|method: &str, path: &str| match method {
            "GET" if path.ends_with("/status/current") => {
                ok(serde_json::json!({"status": "running"}))
            }
            "GET" => ok(serde_json::json!({"status": "running"})),
            _ => ok(upid("qmstop").into()),
        });
        let (base, _) = fake_hypervisor(handler).await;
        let c = client(&base).with_polling(Duration::from_millis(5), Duration::from_millis(50));
        let err = c.stop(3001).await.unwrap_err();
        assert!(err.0.contains("did not finish"), "{err}");
        assert!(!err.0.contains(TOKEN_ID));
    }

    #[test]
    fn the_configured_client_refuses_a_ca_file_without_certificates() {
        let path = std::env::temp_dir().join(format!("mox-pool-ca-{}", std::process::id()));
        std::fs::write(&path, "not a certificate").unwrap();
        let cfg = VmPoolConfig {
            url: "https://hv.lab.example:8006".into(),
            token_id: Secret::new(TOKEN_ID),
            token_secret: Secret::new(SECRET),
            node: "node-1".into(),
            tls: PoolTls::CaFile(path),
            vms: vec![crate::config::PoolVm {
                vmid: 3001,
                hostname: "win-a".into(),
            }],
            snapshot: "Init".into(),
            agent_timeout: Duration::from_secs(600),
            max_lease: None,
            max_vms: None,
        };
        let err = ProxmoxClient::from_config(&cfg).unwrap_err();
        assert!(err.contains("no certificate"), "{err}");
        let ok = ProxmoxClient::from_config(&VmPoolConfig {
            tls: PoolTls::Insecure,
            ..cfg
        })
        .unwrap();
        assert_eq!(ok.allowed, BTreeSet::from([3001]));
    }
}
