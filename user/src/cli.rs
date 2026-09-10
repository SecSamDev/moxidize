use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use moxidize_core::api::user_actions::{
    CreateScenario, LogSubscription, QuickRunConfig, StartScenario, UserAction, UserActionResponse,
};

use crate::{
    output::{persist_report, persist_report_json, persist_report_with_template, result_to_string},
    transport::{process_message, send_action, WsClient},
};

#[derive(clap::ValueEnum, Clone, Debug, Default)]
pub enum ReportFormat {
    #[default]
    Markdown,
    Json,
    Template,
}

#[derive(clap::ValueEnum, Clone, Debug, Default)]
pub enum ApiKeyRole {
    #[default]
    Tester,
    Admin,
    Builder,
    VmSpawner,
    VersionDetector,
}

impl ApiKeyRole {
    pub fn as_wire_str(&self) -> &'static str {
        match self {
            Self::Tester => "tester",
            Self::Admin => "admin",
            Self::Builder => "builder",
            Self::VmSpawner => "vm_spawner",
            Self::VersionDetector => "version_detector",
        }
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "moxidize-cli",
    about = "Moxidize user interface (TUI + command mode)"
)]
pub struct Cli {
    #[arg(long, global = true, help = "Print command responses as JSON")]
    pub json: bool,
    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    Login {
        #[arg(long)]
        username: String,
        #[arg(long)]
        password: Option<String>,
    },
    CreateApiKey {
        #[arg(long, help = "Human-readable label for the key (e.g. 'ci-runner')")]
        label: String,
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
    },
    CreateAgentToken {
        #[arg(
            long,
            help = "Agent's system UUID: 'cat /etc/machine-id' on Linux, \
            '(Get-CimInstance Win32_ComputerSystemProduct).UUID' on Windows"
        )]
        agent_id: String,
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
    },
    CreateEnrollmentToken {
        #[arg(long, value_enum, default_value_t = ApiKeyRole::Tester)]
        role: ApiKeyRole,
        #[arg(
            long,
            help = "Maximum number of agents that may self-enroll with this token (unlimited if omitted)"
        )]
        max_uses: Option<u32>,
        #[arg(
            long,
            help = "Lifetime of the enrollment token in seconds (never expires if omitted)"
        )]
        expires_in_secs: Option<i64>,
    },
    ListAgents,
    RemoveAgent {
        #[arg(long)]
        id: String,
    },
    ListScenarios,
    ListTestScenarios,
    StartScenario {
        #[arg(long)]
        id: String,
        #[arg(long)]
        lab: Option<String>,
    },
    StartScenarioAllLabs {
        #[arg(long)]
        id: String,
    },
    Run {
        #[arg(long, help = "Scenario ID to run")]
        id: Option<String>,
        #[arg(
            long,
            help = "Inline YAML scenario or comma-separated action names (e.g. 'Install,StartService')"
        )]
        inline: Option<String>,
        #[arg(long, help = "Lab ID to run against (repeatable for parallel runs)")]
        lab: Vec<String>,
        #[arg(
            long,
            value_name = "KEY=VALUE",
            help = "Parameter override (repeatable)"
        )]
        param: Vec<String>,
        #[arg(
            long,
            value_name = "KEY=VALUE",
            help = "Variable override (repeatable)"
        )]
        var: Vec<String>,
    },
    StopScenario,
    ListRuns,
    StopRun {
        #[arg(long)]
        id: String,
    },
    Reload,
    CreateScenario {
        #[arg(long)]
        id: String,
        #[arg(long)]
        base_id: String,
    },
    AgentLogs {
        #[arg(long)]
        agent: String,
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    AgentLogsAll {
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    StopAgentLogs,
    AppLogs {
        #[arg(long)]
        agent: String,
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    AppLogsAll {
        #[arg(
            long,
            default_value_t = 30,
            help = "Seconds to wait for log events before exiting"
        )]
        timeout_secs: u64,
        #[arg(
            long,
            default_value_t = 0,
            help = "Maximum log events to receive (0 = unlimited)"
        )]
        max_events: usize,
    },
    StopAppLogs,
    BackupDb {
        #[arg(long)]
        name: String,
    },
    Report {
        #[arg(long)]
        run: Option<String>,
        /// Output format: markdown (default), json, template
        #[arg(long, value_enum, default_value_t = ReportFormat::Markdown)]
        format: ReportFormat,
        /// Path to a Handlebars (.hbs) template file (used with --format template)
        #[arg(long)]
        template: Option<String>,
    },
}

pub fn run_login_command(username: String, password: Option<String>) -> Result<(), String> {
    let final_password = match password {
        Some(v) => v,
        None => rpassword::prompt_password("Password: ")
            .map_err(|e| format!("failed to read password: {e}"))?,
    };

    let response = crate::transport::authenticate_user(&username, &final_password)?;
    crate::auth::save_session_token(&response.token)?;
    println!(
        "Login successful for user '{}' (expires in {} seconds)",
        response.user_id, response.expires_in
    );
    Ok(())
}

pub fn run_create_api_key_command(
    label: String,
    role: ApiKeyRole,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create API keys). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_api_key(&session_token, &label, role.as_wire_str())
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create API key: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!("Created API key (role={}):", response.role);
        println!("{}", response.api_key);
        println!();
        println!("Use it via:");
        println!("  export MOXIDIZE_TOKEN='{}'", response.api_key);
        println!("or place it in the agent's token file (see agent/src/auth.rs — MOXIDIZE_TOKEN takes precedence).");
    }
    Ok(())
}

pub fn run_create_agent_token_command(
    agent_id: String,
    role: ApiKeyRole,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create agent tokens). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_agent_token(&session_token, &agent_id, role.as_wire_str())
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create agent token: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!(
            "Created agent token (agent_id={}, role={}):",
            response.agent_id, response.role
        );
        println!("{}", response.agent_token);
        println!();
        println!("On the target machine, either:");
        println!("  export MOXIDIZE_TOKEN='{}'", response.agent_token);
        println!("or write it to the agent's token file (agent/src/auth.rs — MOXIDIZE_TOKEN takes precedence):");
        println!("  Linux:   /opt/moxidize/agent.token");
        println!("  Windows: C:\\ProgramData\\Moxidize\\agent.token");
    }
    Ok(())
}

pub fn run_create_enrollment_token_command(
    role: ApiKeyRole,
    max_uses: Option<u32>,
    expires_in_secs: Option<i64>,
    as_json: bool,
) -> Result<(), String> {
    let session_token = crate::auth::load_session_token().map_err(|e| {
        format!(
            "No session token found. Run 'moxidize-cli login --username <admin-user>' first \
             (an Admin account is required to create enrollment tokens). (Details: {e})"
        )
    })?;

    let response = crate::transport::create_enrollment_token(&session_token, role.as_wire_str(), max_uses, expires_in_secs)
        .map_err(|e| match e {
            crate::transport::ApiKeyError::Forbidden => {
                "Server rejected the request (403). Your session may be expired or you're not \
                 logged in as an Admin. Run 'moxidize-cli login --username <admin-user>' and try again."
                    .to_string()
            }
            crate::transport::ApiKeyError::Other(msg) => format!("failed to create enrollment token: {msg}"),
        })?;

    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
    } else {
        println!(
            "Created enrollment token (role={}, max_uses={:?}, expires_at={:?}):",
            response.role, response.max_uses, response.expires_at
        );
        println!("{}", response.enrollment_token);
        println!();
        println!("Paste it into .cargo/config.toml's [env] table as MOXIDIZE_ENROLL_TOKEN,");
        println!("then rebuild the agent for Linux/Windows. Any machine running that binary");
        println!("will self-enroll on first start and receive its own unique agent token.");
    }
    Ok(())
}

pub fn run_cli_command(client: &mut WsClient, command: Commands, as_json: bool) {
    match command {
        Commands::Login { .. } => {
            eprintln!("login is handled directly before websocket connection");
        }
        Commands::CreateApiKey { .. } => {
            eprintln!("create-api-key is handled directly before websocket connection");
        }
        Commands::CreateAgentToken { .. } => {
            eprintln!("create-agent-token is handled directly before websocket connection");
        }
        Commands::CreateEnrollmentToken { .. } => {
            eprintln!("create-enrollment-token is handled directly before websocket connection");
        }
        Commands::ListAgents => run_single_action(client, UserAction::EnumerateAgents, as_json),
        Commands::RemoveAgent { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::RemoveAgent(id), as_json);
            }
        }
        Commands::ListScenarios => {
            run_single_action(client, UserAction::EnumerateScenarios, as_json)
        }
        Commands::ListTestScenarios => {
            run_single_action(client, UserAction::EnumerateTestingScenarios, as_json)
        }
        Commands::StartScenario { id, lab } => {
            if require_non_empty("--id", &id) {
                run_single_action(
                    client,
                    UserAction::StartScenario(StartScenario { id, lab }),
                    as_json,
                );
            }
        }
        Commands::StartScenarioAllLabs { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::StartScenarioAllLabs(id), as_json);
            }
        }
        Commands::Run {
            id,
            inline,
            lab,
            param,
            var,
        } => {
            if id.as_deref().map(|s| s.trim().is_empty()).unwrap_or(false) {
                eprintln!("Error: --id must not be empty");
                return;
            }
            if inline
                .as_deref()
                .map(|s| s.trim().is_empty())
                .unwrap_or(false)
            {
                eprintln!("Error: --inline must not be empty");
                return;
            }
            if id.is_none() && inline.is_none() {
                eprintln!("Error: either --id or --inline is required");
                return;
            }
            let overrides = parse_kv_pairs(param);
            let variable_overrides = parse_kv_pairs(var);
            if lab.len() > 1 {
                // Multiple labs → start each in parallel (one QuickRun per lab)
                for lab_id in lab {
                    let config = QuickRunConfig {
                        scenario_id: id.clone(),
                        inline_scenario: inline.clone(),
                        lab: Some(lab_id),
                        parameter_overrides: overrides.clone(),
                        variable_overrides: variable_overrides.clone(),
                        remote_server_url: None,
                    };
                    run_single_action(client, UserAction::QuickRun(config), as_json);
                }
            } else {
                let config = QuickRunConfig {
                    scenario_id: id,
                    inline_scenario: inline,
                    lab: lab.into_iter().next(),
                    parameter_overrides: overrides,
                    variable_overrides: variable_overrides,
                    remote_server_url: None,
                };
                run_single_action(client, UserAction::QuickRun(config), as_json)
            }
        }
        Commands::StopScenario => run_single_action(client, UserAction::StopScenario, as_json),
        Commands::ListRuns => run_single_action(client, UserAction::ListRuns, as_json),
        Commands::StopRun { id } => {
            if require_non_empty("--id", &id) {
                run_single_action(client, UserAction::StopRun(id), as_json);
            }
        }
        Commands::Reload => run_single_action(client, UserAction::ReloadScenarios, as_json),
        Commands::CreateScenario { id, base_id } => {
            if require_non_empty("--id", &id) && require_non_empty("--base-id", &base_id) {
                run_single_action(
                    client,
                    UserAction::CreateScenario(CreateScenario { base_id, id }),
                    as_json,
                );
            }
        }
        Commands::AgentLogs {
            agent,
            timeout_secs,
            max_events,
        } => {
            if require_non_empty("--agent", &agent) {
                run_stream_action(
                    client,
                    UserAction::AgentLogs(LogSubscription { agent }),
                    Duration::from_secs(timeout_secs),
                    max_events,
                    as_json,
                );
            }
        }
        Commands::AgentLogsAll {
            timeout_secs,
            max_events,
        } => run_stream_action(
            client,
            UserAction::AgentLogsAll,
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
        Commands::StopAgentLogs => run_no_response_action(client, UserAction::StopAgentLogs),
        Commands::AppLogs {
            agent,
            timeout_secs,
            max_events,
        } => {
            if require_non_empty("--agent", &agent) {
                run_stream_action(
                    client,
                    UserAction::AppLogs(LogSubscription { agent }),
                    Duration::from_secs(timeout_secs),
                    max_events,
                    as_json,
                );
            }
        }
        Commands::AppLogsAll {
            timeout_secs,
            max_events,
        } => run_stream_action(
            client,
            UserAction::AppLogsAll,
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
        Commands::StopAppLogs => run_no_response_action(client, UserAction::StopAppLogs),
        Commands::BackupDb { name } => {
            if require_non_empty("--name", &name) {
                run_single_action(client, UserAction::BackupDB(name), as_json);
            }
        }
        Commands::Report {
            run,
            format,
            template,
        } => run_report_action(client, run, format, template, as_json),
    }
}

fn utc_time_str() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(dur) => {
            let s = dur.as_secs();
            format!("{:02}:{:02}:{:02}", (s / 3600) % 24, (s / 60) % 60, s % 60)
        }
        Err(_) => "??:??:??".to_string(),
    }
}

fn require_non_empty(field: &str, value: &str) -> bool {
    if value.trim().is_empty() {
        eprintln!("Error: '{}' must not be empty", field);
        false
    } else {
        true
    }
}

fn parse_kv_pairs(pairs: Vec<String>) -> std::collections::BTreeMap<String, String> {
    pairs
        .into_iter()
        .filter_map(|s| {
            let (k, v) = s.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect()
}

fn run_single_action(client: &mut WsClient, action: UserAction, as_json: bool) {
    if !send_action(client, &action) {
        eprintln!("failed to send command");
        return;
    }

    // Spawn a background thread that prints dots to stderr every 2 s so the
    // user knows the command is still running. Skipped in JSON mode to avoid
    // corrupting machine-readable output.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let dots_thread = if !as_json {
        Some(std::thread::spawn(move || {
            use std::io::Write;
            loop {
                match done_rx.recv_timeout(Duration::from_secs(2)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        eprint!(".");
                        let _ = std::io::stderr().flush();
                    }
                    _ => break,
                }
            }
        }))
    } else {
        drop(done_rx);
        None
    };

    let outcome = {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        loop {
            if started_at.elapsed() >= timeout {
                break Err("command timed out waiting for server response".to_string());
            }
            match process_message(client) {
                Ok(UserActionResponse::None) => continue,
                Ok(response) => break Ok(response),
                Err(e) => break Err(format!("failed to read server response: {e}")),
            }
        }
    };

    drop(done_tx);
    if let Some(t) = dots_thread {
        let _ = t.join();
        eprintln!();
    }

    match outcome {
        Ok(response) => print_response(response, as_json),
        Err(e) => eprintln!("{e}"),
    }
}

fn run_no_response_action(client: &mut WsClient, action: UserAction) {
    if send_action(client, &action) {
        println!("request sent");
    } else {
        eprintln!("failed to send command");
    }
}

fn run_stream_action(
    client: &mut WsClient,
    action: UserAction,
    timeout: Duration,
    max_events: usize,
    as_json: bool,
) {
    if !send_action(client, &action) {
        eprintln!("failed to send stream command");
        return;
    }

    let started_at = Instant::now();
    let mut events = 0usize;
    loop {
        if started_at.elapsed() >= timeout {
            return;
        }
        if max_events > 0 && events >= max_events {
            return;
        }
        match process_message(client) {
            Ok(UserActionResponse::None) => continue,
            Ok(UserActionResponse::Logs(v)) => {
                events += 1;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::Logs(v.clone())).unwrap()
                    );
                } else {
                    println!("[{}] [{}] {}", utc_time_str(), v.agent, v.msg);
                }
            }
            Ok(UserActionResponse::AppLogs(v)) => {
                events += 1;
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::AppLogs(v.clone())).unwrap()
                    );
                } else {
                    println!("[{}] [{}] {}", utc_time_str(), v.file, v.msg);
                }
            }
            Ok(UserActionResponse::AgentCompletion(v)) => {
                if as_json {
                    println!(
                        "{}",
                        serde_json::to_string(&UserActionResponse::AgentCompletion(v)).unwrap()
                    );
                } else {
                    println!("completion {}/{}", v.0, v.1);
                }
            }
            Ok(other) => {
                print_response(other, as_json);
            }
            Err(e) => {
                eprintln!("failed to read stream response: {e}");
                return;
            }
        }
    }
}

fn run_report_action(
    client: &mut WsClient,
    run: Option<String>,
    format: ReportFormat,
    template: Option<String>,
    as_json: bool,
) {
    if !send_action(client, &UserAction::Report(run)) {
        eprintln!("failed to send command");
        return;
    }

    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let dots_thread = if !as_json {
        Some(std::thread::spawn(move || {
            use std::io::Write;
            loop {
                match done_rx.recv_timeout(Duration::from_secs(2)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        eprint!(".");
                        let _ = std::io::stderr().flush();
                    }
                    _ => break,
                }
            }
        }))
    } else {
        drop(done_rx);
        None
    };

    let outcome = {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        loop {
            if started_at.elapsed() >= timeout {
                break Err("command timed out waiting for server response".to_string());
            }
            match process_message(client) {
                Ok(UserActionResponse::None) => continue,
                Ok(response) => break Ok(response),
                Err(e) => break Err(format!("failed to read server response: {e}")),
            }
        }
    };

    drop(done_tx);
    if let Some(t) = dots_thread {
        let _ = t.join();
        eprintln!();
    }

    match outcome {
        Err(e) => eprintln!("{e}"),
        Ok(UserActionResponse::Report(rprt)) => {
            if as_json {
                println!("{}", serde_json::to_string_pretty(&rprt.data).unwrap());
                return;
            }
            let result = match format {
                ReportFormat::Json => persist_report_json(&rprt.id, &rprt.data),
                ReportFormat::Template => {
                    persist_report_with_template(&rprt.id, &rprt.data, template.as_deref())
                }
                ReportFormat::Markdown => persist_report(&rprt.id, &rprt.report),
            };
            match result {
                Ok(file_name) => println!("Generated report {file_name}"),
                Err(e) => eprintln!("failed to save report: {e}"),
            }
        }
        Ok(other) => print_response(other, as_json),
    }
}

fn print_response(response: UserActionResponse, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
        return;
    }

    match response {
        UserActionResponse::EnumerateAgents(v) => {
            println!("Agents:");
            for item in v {
                let status = if item.connected {
                    "connected"
                } else {
                    "disconnected"
                };
                println!(
                    "- {} ({}) [{}] last_seen_ms={:?}",
                    item.agent.id, item.agent.hostname, status, item.last_seen_ms
                );
            }
        }
        UserActionResponse::EnumerateScenarios(v) => {
            println!("Scenarios:");
            for item in v {
                println!(
                    "- {} (scenes={}, labs={}): {}",
                    item.name, item.scene_count, item.laboratory_count, item.description
                );
            }
        }
        UserActionResponse::RemoveAgent(v) => println!("Remove agent {}", result_to_string(v)),
        UserActionResponse::EnumerateTestingScenarios(v) => {
            println!("Testing Scenarios:");
            for item in v {
                let base = item.base.as_deref().unwrap_or("-");
                println!(
                    "- {} (base={base}, status={:?}, scenes={}, labs={}): {}",
                    item.id, item.status, item.scene_count, item.laboratory_count, item.description
                );
            }
        }
        UserActionResponse::BackupDB(v) => println!("Server Backup status {}", result_to_string(v)),
        UserActionResponse::StartScenario(v) => match v {
            Ok(run_id) => println!("Start scenario OK (run_id={run_id})"),
            Err(e) => println!("Start scenario ERR: {e}"),
        },
        UserActionResponse::StartScenarioAllLabs(v) => match v {
            Ok(run_ids) => {
                println!("Start scenario OK ({} runs)", run_ids.len());
                for run_id in run_ids {
                    println!("  run_id={run_id}");
                }
            }
            Err(e) => println!("Start scenario ERR: {e}"),
        },
        UserActionResponse::QuickRunStarted(v) => match v {
            Ok(run_id) => println!("Quick run started (run_id={run_id})"),
            Err(e) => println!("Quick run ERR: {e}"),
        },
        UserActionResponse::StopScenario(v) => println!("Stop scenario {}", result_to_string(v)),
        UserActionResponse::StopRun(v) => println!("Stop run {}", result_to_string(v)),
        UserActionResponse::ListRuns(v) => {
            println!("Runs:");
            for item in v {
                println!(
                    "- {} scenario={} state={:?} {}/{} tasks",
                    item.run_id, item.scenario, item.state, item.completed_tasks, item.total_tasks
                );
            }
        }
        UserActionResponse::CreateScenario(v) => {
            println!("Create scenario {}", result_to_string(v))
        }
        UserActionResponse::ResyncTestingScenario(v) => {
            println!("Resync scenario {}", result_to_string(v))
        }
        UserActionResponse::Report(rprt) => match persist_report(&rprt.id, &rprt.report) {
            Ok(file_name) => println!("Generated report {file_name}"),
            Err(e) => eprintln!("failed to save report: {e}"),
        },
        UserActionResponse::Logs(v) => println!("[{}] {}", v.agent, v.msg),
        UserActionResponse::AppLogs(v) => println!("[{}] {}", v.file, v.msg),
        UserActionResponse::AgentCompletion(v) => println!("completion {}/{}", v.0, v.1),
        UserActionResponse::None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_parse_key_value_pairs_and_skip_malformed_entries() {
        let result = parse_kv_pairs(vec!["a=1".into(), "malformed".into(), "b=2".into()]);

        let expected: std::collections::BTreeMap<String, String> = [
            ("a".to_string(), "1".to_string()),
            ("b".to_string(), "2".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(result, expected);
    }

    #[test]
    fn should_return_empty_map_for_empty_input() {
        let result = parse_kv_pairs(Vec::new());
        assert!(result.is_empty());
    }

    #[test]
    fn should_reject_blank_value_in_require_non_empty() {
        assert!(!require_non_empty("field", "   "));
    }

    #[test]
    fn should_accept_non_empty_value_in_require_non_empty() {
        assert!(require_non_empty("field", "value"));
    }
}
