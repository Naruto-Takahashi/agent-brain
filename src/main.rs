//! `brain`：配布可能な Obsidian 外部脳エンジン（Phase 1 MVP ＋ Phase 2 Retrieval & 更新）。

mod brief;
mod capture;
mod check;
mod checks;
mod chunk;
mod cli;
mod config;
mod connect;
mod doctor;
mod error;
mod eval;
mod frontmatter;
mod git;
mod hooks;
mod idempotency;
mod index;
mod init;
mod journal;
mod lint;
mod note;
mod oplog;
mod output;
mod read;
mod reflect;
mod search;
mod secrets;
mod sync;
mod textnorm;
mod update;
mod vault;

use clap::Parser;
use cli::{Cli, Command, HooksAction, JournalAction, NoteAction, Scope};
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
        Command::Note { action } => {
            let v = Vault::resolve(explicit)?;
            match action {
                NoteAction::New {
                    title,
                    dir,
                    kind,
                    tags,
                    by,
                    body,
                } => {
                    let body = match body {
                        Some(b) if b == "-" => Some(vault::read_text_arg(&[b])?),
                        other => other,
                    };
                    note::run(
                        &v,
                        &title,
                        dir.as_deref(),
                        kind.as_deref(),
                        &tags,
                        by.as_deref(),
                        body.as_deref(),
                    )
                }
                NoteAction::Edit {
                    target,
                    expected_rev,
                    old,
                    new,
                } => update::edit(&v, &target, &expected_rev, &old, &new),
                NoteAction::Update {
                    target,
                    expected_rev,
                    text,
                } => {
                    let text = vault::read_text_arg(&text)?;
                    update::update(&v, &target, &expected_rev, &text)
                }
            }
        }
        Command::Lint { strict } => {
            let v = Vault::resolve(explicit)?;
            lint::run(&v, strict)
        }
        Command::Brief { budget } => {
            let v = Vault::resolve(explicit)?;
            brief::run(&v, budget, as_json)
        }
        Command::Reindex { full } => {
            let v = Vault::resolve(explicit)?;
            index::run(&v, full)
        }
        Command::Find {
            queries,
            scope,
            as_of,
            limit,
        } => {
            let v = Vault::resolve(explicit)?;
            let as_of = match as_of {
                Some(d) => vault::validate_date(&d)?,
                None => chrono::Local::now().date_naive(),
            };
            let opts = search::Opts {
                queries,
                scope_all: scope == Scope::All,
                as_of,
                limit,
                budget: search::FIND_BUDGET,
            };
            search::run(&v, &opts)
        }
        Command::Read {
            target,
            section,
            budget,
        } => {
            let v = Vault::resolve(explicit)?;
            read::run(&v, &target, section.as_deref(), budget)
        }
        Command::Correct {
            target,
            expected_rev,
            text,
        } => {
            let v = Vault::resolve(explicit)?;
            let text = vault::read_text_arg(&text)?;
            update::correct(&v, &target, &expected_rev, &text)
        }
        Command::Supersede {
            target,
            expected_rev,
            title,
            effective,
            by,
            text,
        } => {
            let v = Vault::resolve(explicit)?;
            let text = vault::read_text_arg(&text)?;
            update::supersede(
                &v,
                &target,
                &expected_rev,
                &title,
                effective.as_deref(),
                by.as_deref(),
                &text,
            )
        }
        Command::Retract {
            target,
            expected_rev,
            reason,
            restore_previous,
        } => {
            let v = Vault::resolve(explicit)?;
            update::retract(&v, &target, &expected_rev, &reason, restore_previous)
        }
        Command::Mv {
            target,
            new_title,
            expected_rev,
        } => {
            let v = Vault::resolve(explicit)?;
            update::mv(&v, &target, &expected_rev, &new_title)
        }
        Command::Reflect(args) => {
            let v = Vault::resolve(explicit)?;
            if args.prepare {
                return reflect::prepare(&v, args.budget, as_json);
            }
            if args.approve_pending {
                return reflect::approve_pending(&v, args.by.as_deref());
            }
            let input = match &args.file {
                Some(p) => std::fs::read_to_string(p)
                    .map_err(|e| AppError::config(format!("{} を読めません: {e}", p.display())))?,
                None => vault::read_text_arg(&[])?,
            };
            reflect::apply(&v, &input, args.approve, args.by.as_deref())
        }
        Command::Connect { target } => {
            let v = Vault::resolve(explicit)?;
            connect::run(&v, target)
        }
        Command::Sync { no_push, message } => {
            let v = Vault::resolve(explicit)?;
            let repo = git::toplevel(&v.root).ok_or_else(|| {
                AppError::config(format!(
                    "Git リポジトリではありません: {}（git init と初回コミットの後に実行してください）",
                    v.root.display()
                ))
            })?;
            // Vault 外のファイルまでコミット・push しないよう、Vault ＝ リポジトリ直下に限る
            let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            if canon(&v.root) != canon(&repo) {
                return Err(AppError::config(format!(
                    "Vault がリポジトリ直下ではないため同期しません（Vault: {}、リポジトリ: {}）",
                    v.root.display(),
                    repo.display()
                )));
            }
            sync::run(&v, &repo, no_push, message.as_deref())
        }
        Command::Eval { file } => {
            let v = Vault::resolve(explicit)?;
            eval::run(&v, file.as_deref())
        }
    }
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            let wants_json = std::env::args().skip(1).any(|a| a == "--json");
            if !wants_json || matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion)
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
    let writes = cli.command.writes_notes();
    let vault_arg = cli.vault.clone();
    match dispatch(cli) {
        Ok(mut out) => {
            // 書込成功後は索引を自動で増分更新し、直後の `brain find` で見つかるようにする。
            // 書込コマンドのロックは解放済み。索引の失敗は警告に留め、書込の成否は変えない。
            if writes
                && out.code == 0
                && let Ok(v) = Vault::resolve(vault_arg.as_deref())
            {
                let (state, warnings) = index::auto_refresh(&v);
                out.warnings.extend(warnings);
                if let Some(o) = out.data.as_object_mut() {
                    o.insert("index".into(), serde_json::json!(state));
                }
            }
            out.emit(as_json);
            ExitCode::from(out.code)
        }
        Err(e) => {
            output::emit_error(name, &e, as_json);
            ExitCode::from(e.kind.code())
        }
    }
}
