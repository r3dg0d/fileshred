mod cancel;
mod cli;
mod commands;
mod config;
mod exit_codes;
mod explain_text;
mod fs;
mod output;
mod proc;
mod report;
mod wipe;

use clap::{CommandFactory, Parser};
use cli::{Cli, Commands};

fn main() {
    let code = match real_main() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e:#}");
            exit_codes::GENERAL_ERROR
        }
    };
    std::process::exit(code);
}

fn real_main() -> anyhow::Result<i32> {
    let cli = Cli::parse();

    let filter = match (cli.quiet, cli.verbose) {
        (true, _) => "error",
        (false, 0) => "warn",
        (false, 1) => "info",
        (false, _) => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_writer(std::io::stderr)
        .init();

    cancel::install()?;

    match &cli.command {
        Commands::Inspect { path } => commands::inspect::run(&cli, path.clone()),
        Commands::Explain => commands::explain::run(&cli),
        Commands::Delete {
            paths,
            i_understand,
            force,
            unlink_only,
            passes,
            pattern,
            yes,
            allow_hardlinked,
            preview_json,
            confirm_token,
            progress_jsonl,
        } => commands::delete::run(
            &cli,
            paths.clone(),
            commands::delete::Flags {
                i_understand: *i_understand,
                force: *force,
                unlink_only: *unlink_only,
                passes: *passes,
                pattern: pattern.map(Into::into),
                yes: *yes,
                allow_hardlinked: *allow_hardlinked,
                preview_json: *preview_json,
                confirm_token: confirm_token.clone(),
                progress_jsonl: *progress_jsonl,
            },
        ),
        Commands::WipeFreeSpace {
            path,
            i_understand,
            force,
            yes,
        } => commands::wipe_free::run(&cli, path.clone(), *i_understand, *force, *yes),
        Commands::Config => commands::config_cmd::run(&cli),
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(
                clap_complete::Shell::from(*shell),
                &mut cmd,
                name,
                &mut std::io::stdout(),
            );
            Ok(exit_codes::SUCCESS)
        }
    }
}
