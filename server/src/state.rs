use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
};

use actix::Addr;
use moxidize_core::scenario::TestScenario;

use crate::{
    actors::logs::LogServer,
    services::{auth::TokenStore, credentials::CredentialStore, ServerServices},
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
}

/// Registry of connected agent actors, keyed by agent ID.
pub type AgentRegistry = Arc<Mutex<BTreeMap<String, TryDispatchSender>>>;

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
}

impl ServerState {
    /// Returns true if `username` has the Admin role.
    pub fn is_admin_user(&self, username: &str) -> bool {
        self.admin_users
            .iter()
            .any(|u| u.eq_ignore_ascii_case(username))
    }
}
