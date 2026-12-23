use std::process::ExitCode;

use clap::Parser;
use mini_git::cli::Cli;

fn main() -> ExitCode {
    let mut cli = Cli::parse();
    // Clap consumes a trailing separator with no values. In "reset name --"
    // it still matters: name is a revision even if a file has the same name.
    if let mini_git::cli::Command::Reset { paths, .. } = &mut cli.command
        && paths.is_none()
        && std::env::args_os()
            .next_back()
            .is_some_and(|arg| arg == "--")
    {
        *paths = Some(Vec::new());
    }
    match mini_git::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
