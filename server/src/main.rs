use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
};

use actix::{Actor, Addr};
use actix_web::{middleware::Logger, web::Data, App, HttpServer};
use actors::logs::LogServer;
use moxidize_core::scenario::TestScenario;
use repository::memory::{Database, MemoryRepository};
use rustls::server::ServerConfig;
use services::auth::{InMemoryTokenStore, TokenStore};
use services::production::ProductionService;
use state::ServerState;
use telemetry::init_logging;
pub mod actors;
pub mod config;
pub mod controllers;
pub mod domains;
pub mod repository;
pub mod services;
pub mod state;
pub mod telemetry;
pub mod utils;

pub const SERVER_CERTIFICATE: &[u8] = include_bytes!(env!("SERVER_CERTIFICATE"));
pub const SERVER_KEY: &[u8] = include_bytes!(env!("SERVER_KEY"));
pub const SERVER_PORT: &str = env!("SERVER_PORT");

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    init_logging();

    let server_cfg = match config::ServerConfig::from_env() {
        Ok(c) => c,
        Err(e) => {
            log::error!("Server configuration errors:\n{}", e);
            std::process::exit(1);
        }
    };

    let cert_chain = match rustls_pemfile::read_one_from_slice(SERVER_CERTIFICATE) {
        Ok(Some((rustls_pemfile::Item::X509Certificate(v), _))) => vec![v],
        Ok(_) => {
            log::error!("SERVER_CERTIFICATE is not a valid X.509 PEM certificate");
            std::process::exit(1);
        }
        Err(e) => {
            log::error!("Failed to parse SERVER_CERTIFICATE: {:?}", e);
            std::process::exit(1);
        }
    };
    let key_der = match rustls_pemfile::read_one_from_slice(SERVER_KEY) {
        Ok(Some((rustls_pemfile::Item::Pkcs1Key(v), _))) => v.into(),
        Ok(Some((rustls_pemfile::Item::Pkcs8Key(v), _))) => v.into(),
        Ok(Some((rustls_pemfile::Item::Sec1Key(v), _))) => v.into(),
        Ok(_) => {
            log::error!("SERVER_KEY has an unsupported private key format");
            std::process::exit(1);
        }
        Err(e) => {
            log::error!("Failed to parse SERVER_KEY: {:?}", e);
            std::process::exit(1);
        }
    };
    let tls_config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(cert_chain, key_der)
        .unwrap_or_else(|e| {
            log::error!("TLS configuration error: {}", e);
            std::process::exit(1);
        });

    log::info!(
        "Listening on: {}:{}",
        server_cfg.server_address,
        server_cfg.server_port
    );
    let scenarios = Arc::new(RwLock::new(read_test_scenarios(&server_cfg.scenarios_dir)));
    log::info!(
        "Loaded {} scenarios",
        scenarios.read().unwrap_or_else(|p| p.into_inner()).len()
    );
    let database = read_database();
    let db = database.clone();
    let log_server = LogServer::new().start();
    log::info!("Started logserver");
    let agent_registry: state::AgentRegistry = Arc::new(Mutex::new(BTreeMap::new()));
    let token_path = std::env::current_dir().unwrap().join("tokens.json");
    let token_store: Arc<InMemoryTokenStore> =
        Arc::new(InMemoryTokenStore::with_persist_path(token_path));
    let credentials: Arc<RwLock<services::credentials::CredentialStore>> = Arc::new(RwLock::new(
        services::credentials::CredentialStore::from_env()
            .unwrap_or_else(|e| {
                log::warn!("Credential store init failed: {}. Starting with empty store (auth will reject all logins).", e);
                services::credentials::CredentialStore::new()
            })
    ));

    // Reload credentials on SIGHUP without restarting the server.
    #[cfg(unix)]
    {
        let creds = credentials.clone();
        tokio::spawn(async move {
            let mut sig =
                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()) {
                    Ok(s) => s,
                    Err(e) => {
                        log::error!("Failed to register SIGHUP handler: {}", e);
                        return;
                    }
                };
            loop {
                sig.recv().await;
                log::info!("SIGHUP received — reloading credentials");
                match services::credentials::CredentialStore::from_env() {
                    Ok(store) => {
                        *creds.write().unwrap_or_else(|p| p.into_inner()) = store;
                        log::info!("Credentials reloaded successfully");
                    }
                    Err(e) => log::error!("Credential reload failed (keeping previous): {}", e),
                }
            }
        });
    }

    let ts = token_store.clone();
    let cfg = server_cfg.clone();
    let creds = credentials.clone();
    let server = HttpServer::new(move || {
        App::new()
            .app_data(Data::new(create_server_state(
                &scenarios,
                &database,
                &log_server,
                &agent_registry,
                &ts,
                &cfg,
                creds.clone(),
            )))
            .wrap(Logger::default())
            .configure(controllers::config)
    });
    let _ = server
        .bind_rustls_0_22(
            (server_cfg.server_address.as_str(), server_cfg.server_port),
            tls_config,
        )?
        .run()
        .await;
    db.lock().unwrap_or_else(|p| p.into_inner()).save();
    token_store.save().await;
    Ok(())
}

pub fn create_server_state(
    scenarios: &Arc<RwLock<Vec<TestScenario>>>,
    db: &Arc<Mutex<Database>>,
    log_server: &Addr<LogServer>,
    agent_registry: &state::AgentRegistry,
    token_store: &Arc<InMemoryTokenStore>,
    cfg: &config::ServerConfig,
    credentials: Arc<RwLock<services::credentials::CredentialStore>>,
) -> ServerState {
    if let Err(e) = std::fs::create_dir_all(&cfg.log_dir) {
        log::warn!(
            "Could not create log directory '{}': {}",
            cfg.log_dir.display(),
            e
        );
    }
    ServerState {
        services: Arc::new(ProductionService::new(MemoryRepository::new(db, scenarios))),
        scenarios: scenarios.clone(),
        log_server: log_server.clone(),
        token_store: token_store.clone(),
        credentials,
        agent_registry: agent_registry.clone(),
        log_dir: Arc::new(cfg.log_dir.clone()),
        admin_users: cfg.admin_users.clone(),
    }
}

pub fn read_test_scenarios(location: &PathBuf) -> Vec<TestScenario> {
    if !location.exists() {
        if let Err(e) = std::fs::create_dir_all(location) {
            log::warn!(
                "Cannot create scenarios directory '{}': {}",
                location.display(),
                e
            );
            return Vec::new();
        }
    }
    let read_dir = match location.read_dir() {
        Ok(v) => v,
        Err(e) => {
            log::error!(
                "Cannot read scenarios directory '{}': {}",
                location.display(),
                e
            );
            return Vec::new();
        }
    };
    let mut ret = Vec::with_capacity(32);
    for entry in read_dir {
        if let Ok(entry) = entry {
            let content = match std::fs::read_to_string(entry.path()) {
                Ok(v) => v,
                Err(e) => {
                    log::warn!(
                        "Cannot read scenario file '{}': {}",
                        entry.path().display(),
                        e
                    );
                    continue;
                }
            };
            let scenario = match serde_yaml::from_str(&content) {
                Ok(v) => v,
                Err(e) => {
                    log::info!(
                        "Cannot parse Scenario {}: {}",
                        entry.file_name().to_str().unwrap_or_default(),
                        e
                    );
                    continue;
                }
            };
            ret.push(scenario);
        }
    }
    ret
}

pub fn read_database() -> Arc<Mutex<Database>> {
    Arc::new(Mutex::new(Database::load()))
}
