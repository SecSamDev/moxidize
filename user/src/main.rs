use std::{io, time::Duration};

use clap::Parser;

mod cli;
mod auth;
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

    let client = transport::connect_client(Duration::from_secs_f32(0.05))
        .map_err(io::Error::other)?;
    tui::run_tui(client)
}
