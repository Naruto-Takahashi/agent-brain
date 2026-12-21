//! `brain sync`：単発の安全な Git 同期（常駐しない、決定的、fail-closed）。
//!
//! 1. Vault 単位の排他ロック（`.brain/sync.lock`、最大 5 秒待ち、取れなければ終了コード 3）
//! 2. 途中停止状態（rebase / merge / cherry-pick / revert）・detached HEAD・
//!    既定ブランチ（`origin/HEAD`）以外では何も変更せず終了コード 3
//! 3. リモートがあれば fetch → `git pull --rebase --autostash`（競合は `rebase --abort` で戻して 3、
//!    fetch のネットワーク失敗は警告に留めてローカルコミットまで進み、最後に終了コード 4）
//! 4. `git add -A` → `check::run_staged` で検査（違反はステージを解除して終了コード 1）→ 通常コミット
//! 5. ahead があれば `git push`（失敗は終了コード 4）
//! 6. 変更が入った場合、SQLite 索引が既にあれば増分更新する

use crate::check;
use crate::error::{AppError, AppResult};
use crate::git;
use crate::index;
use crate::output::Output;
use crate::vault::{FileLock, Vault};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// 別プロセスの `brain sync` を待つ上限。
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// 途中停止状態を示す Git 管理ファイル（`git rev-parse --git-path` で解決する）。
const IN_PROGRESS: &[&str] = &[
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
];

/// ステージ対象から常に外す状態ディレクトリ（ロックファイル・索引の誤コミット防止）。
const EXCLUDE_STATE: &str = ":(top,exclude,glob)**/.brain/**";

struct GitRun {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// 対話プロンプトを禁止して git を実行する（認証待ちで固まらない）。
fn run_git(repo: &Path, args: &[&str]) -> AppResult<GitRun> {
    let out = git::git(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| AppError::runtime(format!("git を実行できません: {e}")))?;
    Ok(GitRun {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

fn git_path(repo: &Path, name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(git::output_str(repo, &["rev-parse", "--git-path", name])?);
    Some(if p.is_absolute() { p } else { repo.join(p) })
}

fn in_progress(repo: &Path) -> Option<&'static str> {
    IN_PROGRESS
        .iter()
        .copied()
        .find(|n| git_path(repo, n).is_some_and(|p| p.exists()))
}

fn unmerged(repo: &Path) -> Vec<String> {
    git::output_str(repo, &["diff", "--name-only", "--diff-filter=U"])
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn head(repo: &Path) -> Option<String> {
    git::resolve_commit(repo, "HEAD")
}

/// 同期先リモート：上流ブランチのリモート、無ければ `origin`、無ければ最初のリモート。
fn remote_of(repo: &Path, branch: &str) -> Option<String> {
    if let Some(r) = git::config_get(repo, &format!("branch.{branch}.remote"))
        && !r.is_empty()
        && r != "."
    {
        return Some(r);
    }
    let remotes = git::output_str(repo, &["remote"])?;
    let list: Vec<&str> = remotes.lines().filter(|l| !l.is_empty()).collect();
    list.iter()
        .find(|r| **r == "origin")
        .or_else(|| list.first())
        .map(|r| r.to_string())
}

fn upstream(repo: &Path) -> Option<String> {
    git::output_str(
        repo,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .filter(|s| !s.is_empty())
}

/// ステージを解除する（初回コミット前は index から全削除、作業ツリーは触らない）。
fn unstage(repo: &Path) {
    let args: &[&str] = if head(repo).is_some() {
        &["reset", "-q"]
    } else {
        &["rm", "--cached", "-r", "-q", "--ignore-unmatch", "--", ":/"]
    };
    let _ = run_git(repo, args);
}

pub fn default_message() -> String {
    format!(
        "auto: vault sync {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    )
}

pub fn run(vault: &Vault, repo: &Path, no_push: bool, message: Option<&str>) -> AppResult<Output> {
    let message = match message {
        Some(m) if m.trim().is_empty() => {
            return Err(AppError::config("--message が空です"));
        }
        Some(m) => m.to_string(),
        None => default_message(),
    };

    // 1. Vault 単位の排他ロック
    let state = vault.state_dir();
    std::fs::create_dir_all(&state)?;
    let _lock =
        FileLock::try_acquire_for(&state.join("sync.lock"), LOCK_WAIT)?.ok_or_else(|| {
            AppError::conflict(format!(
                "別の brain sync が実行中です（{} 秒待っても .brain/sync.lock を取得できません）",
                LOCK_WAIT.as_secs()
            ))
        })?;

    // 2. 途中停止状態・detached HEAD・未解決コンフリクト
    if let Some(name) = in_progress(repo) {
        return Err(AppError::conflict(format!(
            "Git 操作が途中で止まっています（{name}）。解決または中止してから再実行してください"
        )));
    }
    let branch = git::output_str(repo, &["symbolic-ref", "-q", "--short", "HEAD"])
        .filter(|b| !b.is_empty())
        .ok_or_else(|| {
            AppError::conflict(
                "detached HEAD です。ブランチをチェックアウトしてから再実行してください",
            )
        })?;
    let conflicted = unmerged(repo);
    if !conflicted.is_empty() {
        return Err(AppError::conflict(format!(
            "未解決のコンフリクトがあります: {}",
            conflicted.join(", ")
        )));
    }

    // 3. 既定ブランチの確認（分岐防止）
    if let Some(def) = git::output_str(
        repo,
        &["symbolic-ref", "-q", "--short", "refs/remotes/origin/HEAD"],
    ) {
        let def = def.strip_prefix("origin/").unwrap_or(&def).to_string();
        if !def.is_empty() && def != branch {
            return Err(AppError::conflict(format!(
                "現在のブランチ {branch} がリモートの既定ブランチ {def} と異なるため同期しません"
            )));
        }
    }

    let mut warnings = Vec::new();
    let remote = remote_of(repo, &branch);
    let start_head = head(repo);
    let mut offline = false;

    // 4. pull --rebase --autostash
    if let Some(r) = &remote {
        let f = run_git(repo, &["fetch", "--quiet", r])?;
        if !f.ok {
            offline = true;
            warnings.push(format!(
                "リモート {r} に接続できません（ローカルコミットのみ行います）: {}",
                f.stderr
            ));
        } else if upstream(repo).is_some() {
            let p = run_git(repo, &["pull", "--quiet", "--rebase", "--autostash"])?;
            if !p.ok {
                if in_progress(repo).is_some() {
                    let a = run_git(repo, &["rebase", "--abort"])?;
                    if !a.ok || in_progress(repo).is_some() || head(repo) != start_head {
                        return Err(AppError::conflict(format!(
                            "リモートとの競合を元に戻せませんでした。手動で確認してください: {}",
                            a.stderr
                        )));
                    }
                    return Err(AppError::conflict(format!(
                        "リモートの変更と競合したため同期を中止し、元の状態に戻しました: {}",
                        p.stderr
                    )));
                }
                return Err(AppError::conflict(format!(
                    "git pull --rebase に失敗しました（何もコミットしていません）: {}",
                    p.stderr
                )));
            }
        }
    }
    let pulled = head(repo) != start_head;
    let conflicted = unmerged(repo);
    if !conflicted.is_empty() {
        return Err(AppError::conflict(format!(
            "未解決のコンフリクトが残っているためコミットしません（autostash の変更は git stash にあります）: {}",
            conflicted.join(", ")
        )));
    }

    // 5. ステージ → 検査 → コミット
    let add = run_git(repo, &["add", "-A", "--", ":/", EXCLUDE_STATE])?;
    if !add.ok {
        return Err(AppError::runtime(format!(
            "git add に失敗しました: {}",
            add.stderr
        )));
    }
    let staged = git::git(repo)
        .args(["diff", "--cached", "--quiet"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| AppError::runtime(format!("git を実行できません: {e}")))?
        .code()
        == Some(1);
    let mut commit = None;
    if staged {
        let chk = match check::run_staged(repo) {
            Ok(c) => c,
            Err(e) => {
                unstage(repo);
                return Err(e);
            }
        };
        if chk.code != 0 {
            unstage(repo);
            let mut human = chk.human.clone();
            if !human.is_empty() && !human.ends_with('\n') {
                human.push('\n');
            }
            human.push_str("brain sync: 検査違反のためコミットを中止し、ステージを解除しました\n");
            warnings.extend(chk.warnings);
            return Ok(Output::new(
                "sync",
                json!({
                    "result": "blocked",
                    "branch": branch,
                    "remote": remote,
                    "pulled": pulled,
                    "commit": null,
                    "pushed": false,
                    "offline": offline,
                    "check": chk.data,
                }),
                human,
            )
            .with_code(1)
            .with_warnings(warnings));
        }
        warnings.extend(chk.warnings);
        let c = run_git(repo, &["commit", "-q", "-m", &message])?;
        if !c.ok {
            unstage(repo);
            return Err(AppError::runtime(format!(
                "git commit に失敗しました（ステージを解除しました）: {}{}",
                c.stderr, c.stdout
            )));
        }
        commit = head(repo);
    }

    // 6. push
    let mut pushed = false;
    let mut push_failed = false;
    if let Some(r) = &remote
        && !no_push
        && !offline
        && head(repo).is_some()
    {
        let up = upstream(repo);
        let ahead = match &up {
            Some(_) => git::output_str(repo, &["rev-list", "--count", "@{u}..HEAD"])
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
            None => 1,
        };
        if ahead > 0 {
            let p = match up {
                Some(_) => run_git(repo, &["push", "--quiet"])?,
                None => run_git(repo, &["push", "--quiet", "-u", r, &branch])?,
            };
            if p.ok {
                pushed = true;
            } else {
                push_failed = true;
                warnings.push(format!("git push に失敗しました: {}", p.stderr));
            }
        }
    }

    let result = if pushed {
        "pushed"
    } else if commit.is_some() {
        "committed"
    } else if pulled {
        "pulled"
    } else {
        "noop"
    };
    let code = if offline || push_failed { 4 } else { 0 };

    // 7. 索引が既にあれば増分更新（無ければ作らない）
    let mut index_state = "none";
    if (pulled || commit.is_some()) && index::read_path(vault, index::Db::Main).is_some() {
        let (s, w) = index::auto_refresh(vault);
        index_state = s;
        warnings.extend(w);
    }

    let mut human = format!("brain sync: {result}（branch {branch}");
    if let Some(r) = &remote {
        human.push_str(&format!(", remote {r}"));
    }
    human.push(')');
    if let Some(c) = &commit {
        human.push_str(&format!("\n- commit {} {message}", &c[..c.len().min(12)]));
    }
    if pulled {
        human.push_str("\n- リモートの変更を取り込みました");
    }
    if code == 4 {
        human.push_str("\n- リモートと未同期です（接続回復後に再実行してください）");
    }
    Ok(Output::new(
        "sync",
        json!({
            "result": result,
            "branch": branch,
            "remote": remote,
            "pulled": pulled,
            "commit": commit,
            "message": commit.as_ref().map(|_| &message),
            "pushed": pushed,
            "offline": offline,
            "index": index_state,
        }),
        human,
    )
    .with_code(code)
    .with_warnings(warnings))
}
