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
use services::auth::{InMemoryTokenStore, TokenStore};
use services::production::ProductionService;
use state::ServerState;
use telemetry::init_logging;
pub mod actors;
pub mod config;
pub mod controllers;
pub mod domains;
pub mod paths;
pub mod repository;
pub mod services;
pub mod state;
pub mod telemetry;
pub mod tls;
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

    // Before anything reads or writes state: every path hangs off this directory.
    paths::init(server_cfg.data_dir.clone());
    log::info!(
        "Data directory {} | scenarios {} | profiles {} | logs {} | archive {}",
        server_cfg.data_dir.display(),
        server_cfg.scenarios_dir.display(),
        server_cfg.profiles_dir.display(),
        server_cfg.log_dir.display(),
        server_cfg.runs_dir.display()
    );

    let tls_config = match tls::load_server_tls(&server_cfg.tls) {
        Ok(c) => c,
        Err(e) => {
            log::error!("TLS configuration error: {}", e);
            std::process::exit(1);
        }
    };
    let proxy_tls_config = match &server_cfg.proxy_listen {
        Some(l) => match tls::load_server_tls(&l.tls) {
            Ok(c) => Some(c),
            Err(e) => {
                log::error!("Proxy listener TLS configuration error: {}", e);
                std::process::exit(1);
            }
        },
        None => None,
    };
    // Built once: create_server_state runs once per worker, and the capture sink
    // and HTTP client must be shared by all of them.
    let evidence = match services::evidence::EvidenceStore::open(&server_cfg.runs_dir) {
        Ok(store) => Some(Arc::new(store)),
        Err(e) => {
            log::error!(
                "Cannot open the run evidence directory '{}': {}",
                server_cfg.runs_dir.display(),
                e
            );
            std::process::exit(1);
        }
    };
    if let Some(store) = &evidence {
        if server_cfg.run_retention_days > 0 {
            let removed =
                store.prune_older_than(server_cfg.run_retention_days, utils::now_milliseconds());
            if removed > 0 {
                log::info!(
                    "Removed {} evidence bundle(s) older than {} days",
                    removed,
                    server_cfg.run_retention_days
                );
            }
        }
        // Not only at startup: a server that stays up for months would never prune.
        if server_cfg.run_retention_days > 0 {
            let (store, days) = (store.clone(), server_cfg.run_retention_days);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
                ticker.tick().await; // the startup prune above covers the first one
                loop {
                    ticker.tick().await;
                    let removed = store.prune_older_than(days, crate::utils::now_milliseconds());
                    if removed > 0 {
                        log::info!(
                            "Removed {} evidence bundle(s) older than {} days",
                            removed,
                            days
                        );
                    }
                }
            });
        }
        log::info!("Run evidence is archived under {}", store.root().display());
    }
    let proxy_runtime = match state::ProxyRuntime::build(server_cfg.proxy.clone()) {
        Ok(p) => p.with_evidence(evidence.clone()),
        Err(e) => {
            log::error!("Proxy configuration error: {}", e);
            std::process::exit(1);
        }
    };
    if let Some(path) = &server_cfg.proxy.capture_file {
        log::info!("Recording proxied traffic to {}", path.display());
    }
    // Built before anything listens: a bad CA file must stop the start, not a lease.
    let vm_pool_backend = match &server_cfg.vm_pool {
        Some(pool) => match services::vm_pool::proxmox::ProxmoxClient::from_config(pool) {
            Ok(client) => {
                log::info!(
                    "VM pool for fresh machines: node {} at {}, snapshot '{}', agent timeout {} s, maximum lease {}, VMs {}",
                    pool.node,
                    pool.url,
                    pool.snapshot,
                    pool.agent_timeout.as_secs(),
                    pool.max_lease
                        .map(|d| format!("{} s", d.as_secs()))
                        .unwrap_or_else(|| "none".to_string()),
                    pool.vms
                        .iter()
                        .map(|v| format!("{}:{}", v.vmid, v.hostname))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                if pool.tls == config::PoolTls::Insecure {
                    log::warn!(
                        "MOXIDIZE_PROXMOX_INSECURE is on: the hypervisor's certificate is not checked"
                    );
                }
                Some(Arc::new(client) as Arc<dyn services::vm_pool::VmBackend>)
            }
            Err(e) => {
                log::error!("VM pool configuration error: {}", e);
                std::process::exit(1);
            }
        },
        None => None,
    };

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
    let saver = repository::saver::Saver::spawn(
        &database,
        paths::get().database_dir.clone(),
        repository::saver::SAVE_WINDOW,
    );
    database
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .attach_saver(saver.signal());
    let log_server = LogServer::new().start();
    log::info!("Started logserver");
    let agent_registry: state::AgentRegistry = Arc::new(Mutex::new(BTreeMap::new()));
    let token_path = paths::get().tokens_path.clone();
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
    let proxy_for_main = proxy_runtime.clone();
    // Built once: the services own the lifecycle tick loop and the traffic buffer, so
    // one per worker would run duplicate ticks and split an agent's traffic.
    let shared_state = create_server_state(
        &scenarios,
        &database,
        &log_server,
        &agent_registry,
        &ts,
        &cfg,
        creds,
        &proxy_for_main,
        vm_pool_backend,
    );
    let state_main = shared_state.clone();
    let server = HttpServer::new(move || {
        App::new()
            .app_data(Data::new(state_main.clone()))
            .wrap(Logger::default())
            .configure(controllers::config)
    })
    // Do not wait the default 30 s for an open long-poll when stopping.
    .shutdown_timeout(5)
    .bind_rustls_0_22(
        (server_cfg.server_address.as_str(), server_cfg.server_port),
        tls_config,
    )?
    .run();

    // Optional second listener that serves only the interception proxy, with its own
    // certificate (the one the application under test trusts).
    let proxy_server = match (&server_cfg.proxy_listen, proxy_tls_config) {
        (Some(listen), Some(tls)) => {
            log::info!("Proxy listener on {}:{}", listen.address, listen.port);
            let state_proxy = shared_state.clone();
            let srv = HttpServer::new(move || {
                App::new()
                    .app_data(Data::new(state_proxy.clone()))
                    .wrap(Logger::default())
                    .configure(controllers::proxy::proxy_config)
            })
            .shutdown_timeout(5)
            .bind_rustls_0_22((listen.address.as_str(), listen.port), tls)?
            .run();
            Some(actix_web::rt::spawn(async move {
                let _ = srv.await;
            }))
        }
        _ => None,
    };

    let _ = server.await;
    if let Some(handle) = proxy_server {
        let _ = handle.await;
    }
    if let Some(capture) = &proxy_runtime.capture {
        capture.shutdown();
    }
    if let Some(store) = &evidence {
        // Runs that finished since the last lifecycle tick.
        let n = services::production::archive_all_finished(&db, store, Some(&server_cfg.log_dir));
        if n > 0 {
            log::info!("Archived {} run(s) at shutdown", n);
        }
        // Lines of runs still going are queued for the writer thread too.
        store.flush_traffic();
    }
    // The archive pass above may have changed the database: ask for one last write
    // and have the saver flush it without waiting out its window.
    db.lock().unwrap_or_else(|p| p.into_inner()).save();
    saver.shutdown();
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
    proxy: &state::ProxyRuntime,
    vm_pool_backend: Option<Arc<dyn services::vm_pool::VmBackend>>,
) -> ServerState {
    if let Err(e) = std::fs::create_dir_all(&cfg.log_dir) {
        log::warn!(
            "Could not create log directory '{}': {}",
            cfg.log_dir.display(),
            e
        );
    }
    let services = ProductionService::new_with_evidence_and_logs(
        MemoryRepository::new(db, scenarios),
        proxy.evidence.clone(),
        Some(cfg.log_dir.clone()),
    )
    .with_workspace_dir(paths::get().workspace_dir.clone())
    .with_run_timeout_secs(cfg.run_timeout_secs);
    let services = match (&cfg.vm_pool, vm_pool_backend) {
        (Some(pool), Some(backend)) => {
            let services = services.with_vm_pool(Arc::new(pool.clone()));
            services.spawn_vm_pool_driver(backend);
            services
        }
        _ => services,
    };
    services.load_profiles_from(&cfg.profiles_dir);
    ServerState {
        services: Arc::new(services),
        scenarios: scenarios.clone(),
        log_server: log_server.clone(),
        token_store: token_store.clone(),
        credentials,
        agent_registry: agent_registry.clone(),
        log_dir: Arc::new(cfg.log_dir.clone()),
        admin_users: cfg.admin_users.clone(),
        proxy: proxy.clone(),
        evidence: proxy.evidence.clone(),
    }
}

pub fn read_test_scenarios(location: &PathBuf) -> Vec<TestScenario> {
    let report = moxidize_core::scenario_loader::load_scenarios(location);
    for e in &report.errors {
        log::warn!("Scenario file {}: {}", e.file, e.message);
    }
    if !report.errors.is_empty() {
        log::warn!(
            "{} scenario file(s) in '{}' were skipped",
            report.errors.len(),
            location.display()
        );
    }
    report.scenarios.into_iter().map(|l| l.scenario).collect()
}

pub fn read_database() -> Arc<Mutex<Database>> {
    Arc::new(Mutex::new(Database::load()))
}
