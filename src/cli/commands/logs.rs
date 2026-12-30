use std::io::{self, IsTerminal as _};

use anyhow::Result;
use clap::Subcommand;
use summoning_circle::feature::logs::locate::{self, Source};
use summoning_circle::feature::logs::tail::{self, Options};

use crate::cli::context::Context;

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum LogsCommand {
    /// Print the path to a process's latest log file
    Path {
        /// Name of the process, as it appears in the config file
        name: String,
    },
    /// Show the end of a process's log
    Tail {
        /// Name of the process, as it appears in the config file
        name: String,
        /// How many lines to show
        #[arg(short = 'n', long, default_value_t = 10)]
        lines: usize,
        /// Keep printing new output until interrupted
        #[arg(short, long)]
        follow: bool,
    },
}

pub async fn run(context: &Context, command: LogsCommand) -> Result<()> {
    let source = |name: &str| Source::find(&context.config_path, &context.log_dir, name);
    let stdout = io::stdout();

    match command {
        LogsCommand::Path { name } => locate::print_path(&source(&name)?, &mut stdout.lock()),
        LogsCommand::Tail {
            name,
            lines,
            follow,
        } => {
            let options = Options {
                lines,
                follow,
                terminal: stdout.is_terminal(),
            };
            tail::run(source(&name)?, options, &mut stdout.lock()).await
        }
    }
}
