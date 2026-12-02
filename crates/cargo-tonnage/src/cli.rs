//! The command line. `serve` runs the service, and `rewalk` asks the service to
//! walk a drive again.
//!
//! Cargo runs `cargo tonnage <command>` as `cargo-tonnage tonnage <command>`.
//! The hidden command `tonnage` holds the same commands, so both forms parse
//! alike.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use clap::Parser;
use clap::Subcommand;

use crate::constants::BINARY_NAME;
use crate::constants::DEFAULT_CONFIG_PATH;
use crate::constants::SUBCOMMAND_NAME;
use crate::control;
use crate::control::RewalkTarget;
use crate::service;
use crate::text;

/// The `cargo-tonnage` command line.
#[derive(Debug, Parser)]
#[command(name = BINARY_NAME, version, about, long_about = None)]
pub(crate) struct Cli {
    #[command(subcommand)]
    invocation: Invocation,
}

/// The two ways to give a command.
#[derive(Debug, Subcommand)]
enum Invocation {
    #[command(flatten)]
    Direct(Action),
    /// The word that `cargo tonnage` puts first.
    #[command(name = SUBCOMMAND_NAME, hide = true, subcommand)]
    Cargo(Action),
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Walk each drive, keep its folder sizes and write the sizes file.
    Serve(ConfigArgument),
    /// Ask the running service to walk a drive again.
    Rewalk {
        /// The mount of the drive. Without it, the service walks each drive.
        #[arg(long, value_name = "MOUNT")]
        drive:  Option<PathBuf>,
        #[command(flatten)]
        config: ConfigArgument,
    },
}

#[derive(Debug, Args)]
struct ConfigArgument {
    /// The settings file.
    #[arg(long = "config", value_name = "PATH", default_value = DEFAULT_CONFIG_PATH)]
    path: PathBuf,
}

impl Cli {
    /// Read the command line. An error in it ends the process.
    pub(crate) fn parse_arguments() -> Self { Self::parse() }

    /// Do what the command line asks.
    pub(crate) fn run(self) -> ExitCode {
        let (Invocation::Direct(action) | Invocation::Cargo(action)) = self.invocation;
        match action {
            Action::Serve(config) => exit_code(service::serve(&config.path)),
            Action::Rewalk { drive, config } => {
                let target = drive.map_or(RewalkTarget::AllDrives, RewalkTarget::OneDrive);
                exit_code(control::rewalk(&config.path, &target))
            },
        }
    }
}

/// Print an error on one line and return the exit code.
fn exit_code(outcome: anyhow::Result<()>) -> ExitCode {
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "{BINARY_NAME}: {}",
                text::one_line(&format_args!("{error:#}"))
            );
            ExitCode::FAILURE
        },
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::CommandFactory;
    use clap::Parser;

    use super::Action;
    use super::Cli;
    use super::Invocation;
    use crate::constants::BINARY_NAME;
    use crate::constants::DEFAULT_CONFIG_PATH;
    use crate::constants::SUBCOMMAND_NAME;

    fn action(arguments: &[&str]) -> Option<Action> {
        let cli = Cli::try_parse_from(arguments).ok()?;
        let (Invocation::Direct(action) | Invocation::Cargo(action)) = cli.invocation;
        Some(action)
    }

    #[test]
    fn both_forms_give_the_same_command() {
        for arguments in [
            &[BINARY_NAME, "rewalk", "--drive", "/build"][..],
            &[BINARY_NAME, SUBCOMMAND_NAME, "rewalk", "--drive", "/build"][..],
        ] {
            let parsed = action(arguments);
            assert!(
                matches!(
                    &parsed,
                    Some(Action::Rewalk { drive: Some(drive), config })
                        if drive == Path::new("/build") && config.path == Path::new(DEFAULT_CONFIG_PATH)
                ),
                "{arguments:?} gives {parsed:?}"
            );
        }
    }

    #[test]
    fn serve_reads_the_named_settings_file() {
        let parsed = action(&[BINARY_NAME, "serve", "--config", "/tmp/tonnage.toml"]);
        assert!(
            matches!(parsed, Some(Action::Serve(config)) if config.path == Path::new("/tmp/tonnage.toml"))
        );
    }

    #[test]
    fn the_cargo_word_is_not_in_the_help() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("rewalk"), "{help}");
        assert!(
            !help
                .lines()
                .any(|line| line.trim_start().starts_with(SUBCOMMAND_NAME)),
            "{help}"
        );
    }
}
