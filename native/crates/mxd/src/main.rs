//! `multiplexd serve [--detach] [--data-dir DIR]`, `multiplexd cli ...` and
//! `multiplexd build-id`. Invoked as `multiplex`, the arguments are a CLI
//! command.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use mxd::cli::CliArgs;
use mxd::paths::Paths;

#[derive(Debug, Parser)]
#[command(name = "multiplexd", version, about = "The Multiplex daemon and CLI")]
struct Top {
    #[command(subcommand)]
    command: TopCommand,
}

#[derive(Debug, Subcommand)]
enum TopCommand {
    /// Run the daemon.
    Serve {
        /// Start in the background (if not already running) and return.
        #[arg(long)]
        detach: bool,
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
    /// Talk to the running daemon.
    Cli(CliArgs),
    /// Print this binary's build id (`hello.buildId`) and exit.
    BuildId,
}

#[derive(Debug, Parser)]
#[command(name = "multiplex", version, about = "Multiplex from the command line")]
struct MultiplexCli {
    #[command(flatten)]
    args: CliArgs,
}

fn main() {
    let argv0 = std::env::args_os()
        .next()
        .map(PathBuf::from)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default();
    let code = if argv0 == "multiplex" {
        mxd::cli::run(MultiplexCli::parse().args)
    } else {
        match Top::parse().command {
            TopCommand::Serve { detach, data_dir } => {
                let paths = Paths::resolve(data_dir);
                if detach {
                    mxd::serve::detach(&paths)
                } else {
                    mxd::serve::run(paths)
                }
            }
            TopCommand::Cli(args) => mxd::cli::run(args),
            TopCommand::BuildId => {
                println!("{}", mxd::BUILD_ID);
                0
            }
        }
    };
    std::process::exit(code);
}
