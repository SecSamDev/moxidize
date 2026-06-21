use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use moxidize_core::api::user_actions::{CreateScenario, LogSubscription, StartScenario, UserAction, UserActionResponse};

use crate::{
    output::{persist_report, result_to_string},
    transport::{process_message, send_action, WsClient},
};

#[derive(Parser, Debug)]
#[command(name = "moxidize-cli", about = "Moxidize user interface (TUI + command mode)")]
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
    StopScenario,
    CreateScenario {
        #[arg(long)]
        id: String,
        #[arg(long)]
        base_id: String,
    },
    AgentLogs {
        #[arg(long)]
        agent: String,
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 0)]
        max_events: usize,
    },
    AgentLogsAll {
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 0)]
        max_events: usize,
    },
    StopAgentLogs,
    AppLogs {
        #[arg(long)]
        agent: String,
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 0)]
        max_events: usize,
    },
    AppLogsAll {
        #[arg(long, default_value_t = 30)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 0)]
        max_events: usize,
    },
    StopAppLogs,
    BackupDb {
        #[arg(long)]
        name: String,
    },
    Report,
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

pub fn run_cli_command(client: &mut WsClient, command: Commands, as_json: bool) {
    match command {
        Commands::Login { .. } => {
            eprintln!("login is handled directly before websocket connection");
        }
        Commands::ListAgents => run_single_action(client, UserAction::EnumerateAgents, as_json),
        Commands::RemoveAgent { id } => run_single_action(client, UserAction::RemoveAgent(id), as_json),
        Commands::ListScenarios => run_single_action(client, UserAction::EnumerateScenarios, as_json),
        Commands::ListTestScenarios => {
            run_single_action(client, UserAction::EnumerateTestingScenarios, as_json)
        }
        Commands::StartScenario { id, lab } => {
            run_single_action(client, UserAction::StartScenario(StartScenario { id, lab }), as_json)
        }
        Commands::StartScenarioAllLabs { id } => {
            run_single_action(client, UserAction::StartScenarioAllLabs(id), as_json)
        }
        Commands::StopScenario => run_single_action(client, UserAction::StopScenario, as_json),
        Commands::CreateScenario { id, base_id } => run_single_action(
            client,
            UserAction::CreateScenario(CreateScenario { base_id, id }),
            as_json,
        ),
        Commands::AgentLogs {
            agent,
            timeout_secs,
            max_events,
        } => run_stream_action(
            client,
            UserAction::AgentLogs(LogSubscription { agent }),
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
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
        } => run_stream_action(
            client,
            UserAction::AppLogs(LogSubscription { agent }),
            Duration::from_secs(timeout_secs),
            max_events,
            as_json,
        ),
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
        Commands::BackupDb { name } => run_single_action(client, UserAction::BackupDB(name), as_json),
        Commands::Report => run_single_action(client, UserAction::Report, as_json),
    }
}

fn run_single_action(client: &mut WsClient, action: UserAction, as_json: bool) {
    if !send_action(client, &action) {
        eprintln!("failed to send command");
        return;
    }

    let started_at = Instant::now();
    let timeout = Duration::from_secs(10);
    loop {
        if started_at.elapsed() >= timeout {
            eprintln!("command timed out waiting for server response");
            return;
        }
        match process_message(client) {
            Ok(UserActionResponse::None) => continue,
            Ok(response) => {
                print_response(response, as_json);
                return;
            }
            Err(e) => {
                eprintln!("failed to read server response: {e}");
                return;
            }
        }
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
                    println!("[{}] {}", v.agent, v.msg);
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
                    println!("[{}] {}", v.file, v.msg);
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

fn print_response(response: UserActionResponse, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&response).unwrap());
        return;
    }

    match response {
        UserActionResponse::EnumerateAgents(v) => {
            println!("Agents:");
            for item in v {
                println!("- {item}");
            }
        }
        UserActionResponse::EnumerateScenarios(v) => {
            println!("Scenarios:");
            for item in v {
                println!("- {item}");
            }
        }
        UserActionResponse::RemoveAgent(v) => println!("Remove agent {}", result_to_string(v)),
        UserActionResponse::EnumerateTestingScenarios(v) => {
            println!("Testing Scenarios:");
            for item in v {
                println!("- {item}");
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
        UserActionResponse::StopScenario(v) => println!("Stop scenario {}", result_to_string(v)),
        UserActionResponse::StopRun(v) => println!("Stop run {}", result_to_string(v)),
        UserActionResponse::ListRuns(v) => {
            println!("Runs:");
            for item in v {
                println!("- {item}");
            }
        }
        UserActionResponse::CreateScenario(v) => println!("Create scenario {}", result_to_string(v)),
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
