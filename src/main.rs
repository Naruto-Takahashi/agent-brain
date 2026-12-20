//! `brain`：配布可能な Obsidian 外部脳エンジン（Phase 1 MVP）。

mod brief;
mod capture;
mod check;
mod cli;
mod config;
mod doctor;
mod error;
mod frontmatter;
mod git;
mod hooks;
mod idempotency;
mod init;
mod journal;
mod lint;
mod note;
mod output;
mod secrets;
mod vault;

use clap::Parser;
use cli::{Cli, Command, HooksAction, JournalAction, NoteAction};
use error::{AppError, AppResult};
use output::Output;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use vault::Vault;

fn cwd() -> AppResult<PathBuf> {
    std::env::current_dir().map_err(|e| AppError::runtime(format!("カレントディレクトリ不明: {e}")))
}

/// Git 系コマンドのリポジトリ位置（--vault 優先、無ければカレント）。
fn repo_dir(explicit: Option<&Path>) -> AppResult<PathBuf> {
    let base = match explicit {
        Some(p) => p.to_path_buf(),
        None => cwd()?,
    };
    git::toplevel(&base).ok_or_else(|| {
        AppError::config(format!("Git リポジトリではありません: {}", base.display()))
    })
}

fn dispatch(cli: Cli) -> AppResult<Output> {
    let as_json = cli.json;
    let explicit = cli.vault.as_deref();
    match cli.command {
        Command::Init { path } => {
            let target = path.or_else(|| cli.vault.clone()).map_or_else(cwd, Ok)?;
            init::run(&target)
        }
        Command::Doctor => {
            let root = vault::resolve_root(explicit)?;
            doctor::run(&root)
        }
        Command::Hooks {
            action: HooksAction::Install,
        } => {
            let base = match explicit {
                Some(p) => p.to_path_buf(),
                None => cwd()?,
            };
            hooks::run(&base)
        }
        Command::Check(args) => {
            let repo = repo_dir(explicit)?;
            match args.range {
                Some(r) => check::run_range(&repo, &r),
                None => check::run_staged(&repo),
            }
        }
        Command::Capture { text, by, key } => {
            let v = Vault::resolve(explicit)?;
            let text = vault::read_text_arg(&text)?;
            capture::run(&v, &text, by.as_deref(), key.as_deref())
        }
        Command::Journal { action } => {
            let v = Vault::resolve(explicit)?;
            match action {
                JournalAction::Add {
                    text,
                    date,
                    by,
                    key,
                } => {
                    let text = vault::read_text_arg(&text)?;
                    journal::add(&v, &text, date.as_deref(), by.as_deref(), key.as_deref())
                }
                JournalAction::Show { date } => journal::show(&v, date.as_deref()),
            }
        }
        Command::Note {
            action:
                NoteAction::New {
                    title,
                    kind,
                    tags,
                    by,
                },
        } => {
            let v = Vault::resolve(explicit)?;
            note::run(&v, &title, &kind, &tags, by.as_deref())
        }
        Command::Lint { strict } => {
            let v = Vault::resolve(explicit)?;
            lint::run(&v, strict)
        }
        Command::Brief { budget } => {
            let v = Vault::resolve(explicit)?;
            brief::run(&v, budget, as_json)
        }
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            let wants_json = std::env::args().skip(1).any(|a| a == "--json");
            if !wants_json
                || matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion)
                || e.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            {
                e.exit();
            }
            let msg = e.render().to_string();
            let msg = msg.trim();
            output::emit_error_parts("cli", "config", 2, msg, true);
            return ExitCode::from(2);
        }
    };
    let as_json = cli.json;
    let name = cli.command.name();
    match dispatch(cli) {
        Ok(out) => {
            out.emit(as_json);
            ExitCode::from(out.code)
        }
        Err(e) => {
            output::emit_error(name, &e, as_json);
            ExitCode::from(e.kind.code())
        }
    }
}
