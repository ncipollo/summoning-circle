mod commands;
mod context;
mod info;

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};
use tokio::runtime::Runtime;

use commands::logs::{self, LogsCommand};
use commands::{install, killall, pause, ps, restart, resume, run as run_command, tray, uninstall};
use context::Context;

#[derive(Debug, Parser)]
#[command(name = "summoning-circle", version, about)]
pub struct Cli {
    /// Path to the process config file
    #[arg(long, short, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Print documentation and exit. Bare --info lists the available
    /// topics; --info <TOPIC> prints one.
    #[arg(long, value_name = "TOPIC", num_args = 0..=1)]
    pub info: Option<Option<String>>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Command {
    /// Install summoning-circle as a user launch agent
    Install,
    /// Remove the summoning-circle user launch agent
    Uninstall,
    /// Launch configured processes and keep them alive (foreground)
    Run,
    /// List processes currently tracked by summoning-circle
    Ps {
        /// Emit the records as a JSON array instead of a table
        #[arg(long)]
        json: bool,
    },
    /// Terminate every process currently tracked by summoning-circle
    Killall,
    /// Restart a single tracked process by name
    Restart {
        /// Name of the process, as it appears in the config file
        name: String,
    },
    /// Terminate a tracked process and prevent it from being relaunched
    Pause {
        /// Name of the process, as it appears in the config file
        name: String,
    },
    /// Allow a paused process to be relaunched again
    Resume {
        /// Name of the process, as it appears in the config file
        name: String,
    },
    /// Find and view process logs
    Logs {
        #[command(subcommand)]
        command: LogsCommand,
    },
    /// Launch a persistent macOS menu-bar icon for the tracked processes
    Tray,
}

/// Synchronous entry point. `tray` is routed before any Tokio runtime exists because `tao`'s
/// event loop must own the main thread and builds its own short-lived runtimes per poll tick,
/// which panics if one is already running. Everything else runs inside a runtime.
pub fn run(cli: Cli) -> Result<()> {
    if cli.info.is_none() && cli.command == Some(Command::Tray) {
        let context = Context::new(cli.config)?;
        return tray::run(&context);
    }
    Runtime::new()?.block_on(route(cli))
}

async fn route(cli: Cli) -> Result<()> {
    if let Some(topic) = cli.info {
        return info::run(topic.as_deref());
    }

    let command = cli.command.ok_or_else(|| {
        anyhow!(
            "a subcommand is required: install, uninstall, run, ps, killall, restart, pause, resume, logs, tray"
        )
    })?;
    let config_override = cli.config.clone();
    let context = Context::new(cli.config)?;

    dispatch(command, &context, config_override.as_deref()).await
}

async fn dispatch(
    command: Command,
    context: &Context,
    config_override: Option<&Path>,
) -> Result<()> {
    match command {
        Command::Install => install::run(context, config_override),
        Command::Uninstall => uninstall::run(),
        Command::Run => run_command::run(context).await,
        Command::Ps { json } => ps::run(context, json).await,
        Command::Killall => killall::run(context).await,
        Command::Restart { name } => restart::run(context, &name).await,
        Command::Pause { name } => pause::run(context, &name).await,
        Command::Resume { name } => resume::run(context, &name).await,
        Command::Logs { command } => logs::run(context, command).await,
        Command::Tray => bail!("tray must run outside the async runtime"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{Cli, Command, LogsCommand};

    #[test]
    fn parses_config_and_subcommand() {
        let cli = Cli::parse_from(["summoning-circle", "--config", "/tmp/x.toml", "ps"]);

        assert_eq!(cli.config, Some(PathBuf::from("/tmp/x.toml")));
        assert_eq!(cli.command, Some(Command::Ps { json: false }));
    }

    #[test]
    fn defaults_config_to_none() {
        let cli = Cli::parse_from(["summoning-circle", "run"]);

        assert_eq!(cli.config, None);
        assert_eq!(cli.command, Some(Command::Run));
    }

    #[test]
    fn rejects_unknown_subcommand() {
        let result = Cli::try_parse_from(["summoning-circle", "bogus"]);

        assert!(result.is_err());
    }

    #[test]
    fn parses_bare_info_flag_without_subcommand() {
        let cli = Cli::parse_from(["summoning-circle", "--info"]);

        assert_eq!(cli.info, Some(None));
        assert_eq!(cli.command, None);
    }

    #[test]
    fn parses_info_flag_with_topic() {
        let cli = Cli::parse_from(["summoning-circle", "--info", "usage"]);

        assert_eq!(cli.info, Some(Some("usage".to_string())));
    }

    #[test]
    fn parses_subcommand_without_info() {
        let cli = Cli::parse_from(["summoning-circle", "ps"]);

        assert_eq!(cli.info, None);
        assert_eq!(cli.command, Some(Command::Ps { json: false }));
    }

    #[test]
    fn parses_ps_json_flag() {
        let cli = Cli::parse_from(["summoning-circle", "ps", "--json"]);

        assert_eq!(cli.command, Some(Command::Ps { json: true }));
    }

    #[test]
    fn parses_install_command() {
        let cli = Cli::parse_from(["summoning-circle", "install"]);

        assert_eq!(cli.command, Some(Command::Install));
    }

    #[test]
    fn parses_uninstall_command() {
        let cli = Cli::parse_from(["summoning-circle", "uninstall"]);

        assert_eq!(cli.command, Some(Command::Uninstall));
    }

    #[test]
    fn parses_killall_command() {
        let cli = Cli::parse_from(["summoning-circle", "killall"]);

        assert_eq!(cli.command, Some(Command::Killall));
    }

    #[test]
    fn parses_restart_command_with_name() {
        let cli = Cli::parse_from(["summoning-circle", "restart", "api"]);

        assert_eq!(
            cli.command,
            Some(Command::Restart {
                name: "api".to_string()
            })
        );
    }

    #[test]
    fn parses_pause_command_with_name() {
        let cli = Cli::parse_from(["summoning-circle", "pause", "api"]);

        assert_eq!(
            cli.command,
            Some(Command::Pause {
                name: "api".to_string()
            })
        );
    }

    #[test]
    fn parses_resume_command_with_name() {
        let cli = Cli::parse_from(["summoning-circle", "resume", "api"]);

        assert_eq!(
            cli.command,
            Some(Command::Resume {
                name: "api".to_string()
            })
        );
    }

    #[test]
    fn parses_logs_path() {
        let cli = Cli::parse_from(["summoning-circle", "logs", "path", "api"]);

        assert_eq!(
            cli.command,
            Some(Command::Logs {
                command: LogsCommand::Path {
                    name: "api".to_string()
                }
            })
        );
    }

    #[test]
    fn parses_logs_tail_defaults() {
        let cli = Cli::parse_from(["summoning-circle", "logs", "tail", "api"]);

        assert_eq!(
            cli.command,
            Some(Command::Logs {
                command: LogsCommand::Tail {
                    name: "api".to_string(),
                    lines: 10,
                    follow: false
                }
            })
        );
    }

    #[test]
    fn parses_logs_tail_flags() {
        let cli = Cli::parse_from(["summoning-circle", "logs", "tail", "api", "-n", "3", "-f"]);

        assert_eq!(
            cli.command,
            Some(Command::Logs {
                command: LogsCommand::Tail {
                    name: "api".to_string(),
                    lines: 3,
                    follow: true
                }
            })
        );
    }

    #[test]
    fn parses_tray_command() {
        let cli = Cli::parse_from(["summoning-circle", "tray"]);

        assert_eq!(cli.command, Some(Command::Tray));
    }

    #[test]
    fn rejects_install_uninstall_flag() {
        let result = Cli::try_parse_from(["summoning-circle", "install", "--uninstall"]);

        assert!(result.is_err());
    }
}
