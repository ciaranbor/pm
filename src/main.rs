#![allow(
    clippy::disallowed_methods,
    reason = "clippy.toml lists what only tests/ may not call"
)]
use clap::Parser;

mod cli;
mod dispatch;

fn main() {
    let cli = cli::Cli::parse();
    if let Err(e) = dispatch::run(cli) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
