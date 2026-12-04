use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
};

use actix::Addr;
use moxidize_core::scenario::TestScenario;

use crate::{
    actors::logs::LogServer,
    config::ProxyConfig,
    services::{
        auth::TokenStore,
        capture::{redact::KnownSecrets, CaptureSink, JsonlCaptureSink},
        credentials::CredentialStore,
        evidence::EvidenceStore,
        ServerServices,
    },
};

/// Type-erased handle that pushes a `TryDispatch` message to an agent actor.
/// Storing it as a closure avoids a circular import between `state` and `actors`.
#[derive(Clone)]
pub struct TryDispatchSender(Arc<dyn Fn() + Send + Sync>);

impl TryDispatchSender {
    pub fn new<F: Fn() + Send + Sync + 'static>(f: F) -> Self {
        Self(Arc::new(f))
    }
    pub fn send(&self) {
        (self.0)()
    }
    /// Whether both handles push to the same connection.
    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Registry of connected agent actors, keyed by agent ID.
pub type AgentRegistry = Arc<Mutex<BTreeMap<String, TryDispatchSender>>>;

/// Everything the interception proxy needs that is built once at startup and shared
/// by every worker: settings, the upstream HTTP client and the capture sink.
#[derive(Clone)]
pub struct ProxyRuntime {
    pub config: Arc<ProxyConfig>,
    pub client: reqwest::Client,
    pub capture: Option<Arc<dyn CaptureSink>>,
    /// Secret values learned from redacted headers/keys, per run and bounded. Every later
    /// capture of the run is scrubbed of them, wherever they turn up.
    pub known_secrets: Arc<Mutex<KnownSecrets>>,
    /// Per-run evidence bundles. Exchanges of an agent that is in a run are also filed
    /// under that run, whether or not the global capture file is on.
    pub evidence: Option<Arc<EvidenceStore>>,
    /// Sequence numbers for exchanges when there is no capture sink to hand them out.
    pub seq: Arc<std::sync::atomic::AtomicU64>,
}

impl ProxyRuntime {
    /// Builds the upstream client (no redirects, no environment proxy, the configured
    /// timeout and extra root CA) and opens the capture file when capture is on.
    pub fn build(config: ProxyConfig) -> Result<Self, String> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if let Some(t) = config.upstream_timeout {
            builder = builder.timeout(t);
        }
        if let Some(path) = &config.upstream_ca {
            let pem = std::fs::read(path).map_err(|e| {
                format!(
                    "cannot read MOXIDIZE_PROXY_UPSTREAM_CA '{}': {e}",
                    path.display()
                )
            })?;
            let mut added = 0;
            for der in rustls_pemfile::certs(&mut pem.as_slice()) {
                let der =
                    der.map_err(|e| format!("MOXIDIZE_PROXY_UPSTREAM_CA is not valid PEM: {e}"))?;
                let cert = reqwest::Certificate::from_der(der.as_ref()).map_err(|e| {
                    format!("MOXIDIZE_PROXY_UPSTREAM_CA has an invalid certificate: {e}")
                })?;
                builder = builder.add_root_certificate(cert);
                added += 1;
            }
            if added == 0 {
                return Err(format!(
                    "MOXIDIZE_PROXY_UPSTREAM_CA '{}' has no certificate",
                    path.display()
                ));
            }
        }
        let client = builder
            .build()
            .map_err(|e| format!("cannot build upstream HTTP client: {e}"))?;
        let capture: Option<Arc<dyn CaptureSink>> = match &config.capture_file {
            Some(path) => Some(Arc::new(JsonlCaptureSink::open(path).map_err(|e| {
                format!("cannot open capture file '{}': {e}", path.display())
            })?)),
            None => None,
        };
        Ok(Self {
            config: Arc::new(config),
            client,
            capture,
            known_secrets: Arc::new(Mutex::new(KnownSecrets::default())),
            evidence: None,
            seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
        })
    }

    pub fn with_evidence(mut self, evidence: Option<Arc<EvidenceStore>>) -> Self {
        self.evidence = evidence;
        self
    }

    pub fn next_seq(&self) -> u64 {
        match &self.capture {
            Some(c) => c.next_seq(),
            None => self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
}

#[derive(Clone)]
pub struct ServerState {
    pub log_server: Addr<LogServer>,
    pub services: Arc<dyn ServerServices>,
    pub scenarios: Arc<RwLock<Vec<TestScenario>>>,
    pub token_store: Arc<dyn TokenStore>,
    pub credentials: Arc<RwLock<CredentialStore>>,
    /// Registry for pushing tasks to idle connected agents without polling.
    pub agent_registry: AgentRegistry,
    /// Directory where per-agent log files are written.
    pub log_dir: Arc<PathBuf>,
    /// Usernames granted the Admin role. Sourced from `ADMIN_USERS` env var at startup.
    pub admin_users: Vec<String>,
    pub proxy: ProxyRuntime,
    /// Archived runs, for the list and export endpoints.
    pub evidence: Option<Arc<EvidenceStore>>,
}

impl ServerState {
    /// Whether `user` may stop the run: admins always, otherwise only the user who
    /// started it. Runs nobody owns (version triggers) can be stopped by anyone.
    pub fn may_stop_run(&self, run_id: &str, user: &str, admin: bool) -> bool {
        admin
            || self
                .services
                .run_owner(run_id)
                .map_or(true, |owner| owner.eq_ignore_ascii_case(user))
    }

    /// Stopping every run is allowed when each of them may be stopped.
    pub fn may_stop_all_runs(&self, user: &str, admin: bool) -> bool {
        admin
            || self
                .services
                .list_runs()
                .iter()
                .all(|id| self.may_stop_run(id, user, false))
    }

    /// Returns true if `username` has the Admin role.
    pub fn is_admin_user(&self, username: &str) -> bool {
        self.admin_users
            .iter()
            .any(|u| u.eq_ignore_ascii_case(username))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        actors::logs::LogServer,
        repository::memory::{Database, MemoryRepository},
        services::{credentials::CredentialStore, production::ProductionService},
    };
    use actix::Actor;
    use std::collections::BTreeMap;

    const SCENARIO: &str = r#"
name: owned
description: test
variables: {}
parameters:
  duration: 1s
actions: []
files: []
scene_preparation: {}
scenes:
  - name: s
    phases:
      - Wait
"#;

    #[actix_web::test]
    async fn only_the_owner_or_an_admin_may_stop_a_run() {
        let db = Arc::new(Mutex::new(Database::default()));
        let scenario: TestScenario = serde_yaml::from_str(SCENARIO).unwrap();
        db.lock()
            .unwrap()
            .scenarios
            .insert(scenario.name.clone(), scenario);
        let scenarios = Arc::new(RwLock::new(Vec::<TestScenario>::new()));
        let services = Arc::new(ProductionService::new(MemoryRepository::new(
            &db, &scenarios,
        )));
        let state = ServerState {
            log_server: LogServer::new().start(),
            services: services.clone(),
            scenarios,
            token_store: Arc::new(crate::services::auth::InMemoryTokenStore::new()),
            credentials: Arc::new(RwLock::new(CredentialStore::new())),
            agent_registry: Arc::new(Mutex::new(BTreeMap::new())),
            log_dir: Arc::new(PathBuf::from(".")),
            admin_users: vec!["boss".into()],
            proxy: ProxyRuntime::build(Default::default()).unwrap(),
            evidence: None,
        };
        let mine = services
            .start_scenario_with_lab("owned".into(), None)
            .unwrap();
        services.set_run_owner(&mine, "ana");
        assert_eq!(services.run_owner(&mine).as_deref(), Some("ana"));

        assert!(state.may_stop_run(&mine, "ana", false));
        assert!(state.may_stop_run(&mine, "ANA", false));
        assert!(!state.may_stop_run(&mine, "luis", false));
        assert!(state.may_stop_run(&mine, "boss", true));
        assert!(!state.may_stop_all_runs("luis", false));
        assert!(state.may_stop_all_runs("ana", false));

        let unowned = "run-unowned";
        assert!(
            state.may_stop_run(unowned, "luis", false),
            "unknown runs have no owner"
        );
    }
}
