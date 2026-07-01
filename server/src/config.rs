use std::path::PathBuf;

/// All server configuration sourced from environment variables.
/// Loaded once at startup via [`ServerConfig::from_env`]; the process exits with
/// a human-readable error listing *all* problems rather than panicking on the first.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind the HTTPS server on (default: `0.0.0.0`).
    pub server_address: String,
    /// Port to bind the HTTPS server on.
    pub server_port: u16,
    /// Directory to scan for scenario YAML files (default: `./scenarios`).
    pub scenarios_dir: PathBuf,
    /// Directory to write per-agent log files (default: `./logs`).
    pub log_dir: PathBuf,
    /// Usernames that are granted the Admin role (comma-separated). Empty means no
    /// admin users.
    pub admin_users: Vec<String>,
}

impl ServerConfig {
    /// Load and validate all configuration from environment variables.
    ///
    /// Returns `Err` with a newline-separated list of all problems found, so the
    /// operator sees every misconfiguration in one startup failure rather than
    /// having to fix them one at a time.
    pub fn from_env() -> Result<Self, String> {
        let mut errors: Vec<String> = Vec::new();

        let server_address = std::env::var("SERVER_ADDRESS").unwrap_or_else(|_| "0.0.0.0".into());

        let server_port_str = std::env::var("SERVER_PORT")
            .unwrap_or_else(|_| crate::SERVER_PORT.to_string());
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

        let scenarios_dir = std::env::var("SCENARIOS")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join("scenarios")
            });

        if scenarios_dir.exists() && !scenarios_dir.is_dir() {
            errors.push(format!(
                "SCENARIOS path '{}' exists but is not a directory",
                scenarios_dir.display()
            ));
        }

        let log_dir = std::env::var("MOXIDIZE_LOG_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("logs"));

        let admin_users: Vec<String> = std::env::var("ADMIN_USERS")
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }

        Ok(Self {
            server_address,
            server_port,
            scenarios_dir,
            log_dir,
            admin_users,
        })
    }
}
