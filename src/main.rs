use std::process::ExitCode;

use clap::Parser;
use mini_git::cli::Cli;

fn main() -> ExitCode {
    match mini_git::run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
