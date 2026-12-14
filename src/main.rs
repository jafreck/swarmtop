#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;

fn main() -> ExitCode {
    let cli = swarmtop::cli::Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("swarmtop error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let code = match runtime.block_on(swarmtop::run(cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("swarmtop error: {err}");
            ExitCode::FAILURE
        }
    };
    // Bounded shutdown so in-flight blocking tailer/SQLite passes never hang exit after `q`/SIGTERM.
    runtime.shutdown_timeout(Duration::from_millis(250));
    code
}
