use std::{io, time::Duration};

use clap::Parser;

mod auth;
mod cli;
mod output;
mod transport;
mod tui;

use cli::Cli;

fn main() -> io::Result<()> {
    let cli = Cli::parse();

    if let Some(command) = cli.command {
        if let crate::cli::Commands::Login { username, password } = command {
            if let Err(e) = crate::cli::run_login_command(username, password) {
                eprintln!("login failed: {e}");
            }
            return Ok(());
        }
        if let crate::cli::Commands::CreateApiKey { label, role } = command {
            if let Err(e) = crate::cli::run_create_api_key_command(label, role, cli.json) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return Ok(());
        }
        if let crate::cli::Commands::CreateAgentToken { agent_id, role } = command {
            if let Err(e) = crate::cli::run_create_agent_token_command(agent_id, role, cli.json) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return Ok(());
        }
        if let crate::cli::Commands::CreateEnrollmentToken {
            role,
            max_uses,
            expires_in_secs,
        } = command
        {
            if let Err(e) = crate::cli::run_create_enrollment_token_command(
                role,
                max_uses,
                expires_in_secs,
                cli.json,
            ) {
                eprintln!("{e}");
                std::process::exit(1);
            }
            return Ok(());
        }

        let mut client = match transport::connect_client(Duration::from_secs_f32(0.05)) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("cannot connect to server: {e}");
                return Ok(());
            }
        };
        crate::cli::run_cli_command(&mut client, command, cli.json);
        return Ok(());
    }

    let client =
        transport::connect_client(Duration::from_secs_f32(0.05)).map_err(io::Error::other)?;
    tui::run_tui(client)
}
