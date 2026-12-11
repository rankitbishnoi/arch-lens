//! The `arch-lens` command-line tool.

use clap::Parser;

#[derive(Parser)]
#[command(name = env!("CARGO_BIN_NAME"), version)]
struct Cli;

fn main() {
    Cli::parse();
}
