#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = agenttop::cli::Cli::parse();
    match agenttop::run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("agenttop error: {err}");
            ExitCode::FAILURE
        }
    }
}
