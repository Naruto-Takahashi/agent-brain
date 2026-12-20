use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "brain", version, about = "Multi-agent Obsidian second brain engine")]
struct Cli {
    /// Emit machine-readable JSON output
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a new agent-brain Vault
    Init,
    /// Diagnose environment, hooks, privacy, and index health
    Doctor,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Init => {
            if cli.json {
                println!(r#"{{"status":"not_implemented","command":"init"}}"#);
            } else {
                println!("brain init: Phase 1 skeleton ready");
            }
        }
        Commands::Doctor => {
            if cli.json {
                println!(r#"{{"status":"not_implemented","command":"doctor"}}"#);
            } else {
                println!("brain doctor: Phase 1 skeleton ready");
            }
        }
    }
    Ok(())
}
