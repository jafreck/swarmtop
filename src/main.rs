#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = swarmtop::cli::Cli::parse();
    match swarmtop::run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("swarmtop error: {err}");
            ExitCode::FAILURE
        }
    }
}
