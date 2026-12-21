//! `brain sync`：単発の安全な Git 同期（常駐しない、決定的、fail-closed）。
//!
//! 不変条件：**`git push` に渡る OID は、直前に `check::run_outgoing` が送信範囲の全コミットを
//! 検査して通過させたものだけ**であり、宛先は常に明示的なリモート名と完全修飾 ref
//! （`<oid>:refs/heads/<dest>`）。`remote.pushDefault`・`push.default`・タグ追従の設定に依存しない。
//!
//! 1. Vault 単位の排他ロック（`.brain/sync.lock`、競合のみ最大 5 秒再試行→終了コード 3、I/O 失敗は 4）
//! 2. 途中停止状態（rebase / merge / cherry-pick / revert / sequencer）・detached HEAD・
//!    未解決コンフリクト・**事前にステージ済みの変更**があれば何も変更せず終了コード 3
//! 3. 同期先：`branch.<b>.remote`/`branch.<b>.merge`、無ければ `origin` と同名ブランチ。
//!    リモートが無ければローカルのみ（`local_only: true`）
//! 4. `git fetch --prune <remote>`（失敗は stderr と種別を記録し、ローカルコミットまで進めて終了コード 4）
//! 5. 既定ブランチ（`<remote>/HEAD`）と不一致なら 3、既定ブランチも upstream も不明なら 2、
//!    upstream の追跡先が消えていれば 3
//! 6. 取り込み前に、上流から入るパスの禁止領域（終了コード 1）と、ローカルの無視・未追跡ファイル
//!    との衝突（終了コード 3）を検査してから `git rebase --autostash <fetched-oid>`。
//!    rebase 競合は `rebase --abort`、autostash の適用競合は取り込み前の HEAD へ戻して退避を再適用し、
//!    戻せなければ復旧用の OID を示して終了コード 3
//! 7. `git add -A`（`.brain/` 除外）→ `check::run_staged`（違反はステージを解除して 1）→ 通常コミット
//! 8. push 前に送信範囲の全コミットを `check::run_outgoing` で検査（違反は push せず 1）→ push（失敗は 4）
//! 9. 終了経路を問わず、SQLite 索引が既にあれば増分更新する

use crate::check::{self, Tree};
use crate::error::{AppError, AppResult};
use crate::git::{self, CatFile};
use crate::index;
use crate::output::Output;
use crate::vault::{FileLock, Vault};
use serde_json::{Value, json};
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
    "sequencer",
];

/// ステージ対象から常に外す状態ディレクトリ（ロックファイル・索引の誤コミット防止）。
const EXCLUDE_STATE: &str = ":(top,exclude,glob)**/.brain/**";

struct GitRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl GitRun {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }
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
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
    })
}

/// 成功必須の照会（非 0 終了は「差分なし」ではなく実行不能として伝播する）。
fn query(repo: &Path, args: &[&str]) -> AppResult<String> {
    let r = run_git(repo, args)?;
    if !r.ok() {
        return Err(AppError::runtime(format!(
            "git {} が失敗しました: {}",
            args.join(" "),
            r.stderr
        )));
    }
    Ok(r.stdout)
}

/// 終了コード 0/1 を真偽に、それ以外をエラーにする照会（`--quiet`・`-q` 系）。
fn query_bool(repo: &Path, args: &[&str]) -> AppResult<(bool, String)> {
    let r = run_git(repo, args)?;
    match r.code {
        Some(0) => Ok((true, r.stdout)),
        Some(1) => Ok((false, r.stdout)),
        _ => Err(AppError::runtime(format!(
            "git {} が失敗しました: {}",
            args.join(" "),
            r.stderr
        ))),
    }
}

fn in_progress(repo: &Path) -> AppResult<Option<&'static str>> {
    for n in IN_PROGRESS {
        let p = PathBuf::from(query(repo, &["rev-parse", "--git-path", n])?);
        let p = if p.is_absolute() { p } else { repo.join(p) };
        if p.exists() {
            return Ok(Some(n));
        }
    }
    Ok(None)
}

fn unmerged(repo: &Path) -> AppResult<Vec<String>> {
    Ok(query(repo, &["diff", "--name-only", "--diff-filter=U"])?
        .lines()
        .map(str::to_string)
        .collect())
}

/// index に HEAD（未作成なら空 tree）との差分があるか。
fn has_staged(repo: &Path) -> AppResult<bool> {
    let (clean, _) = query_bool(repo, &["diff", "--cached", "--quiet"])?;
    Ok(!clean)
}

fn head(repo: &Path) -> AppResult<Option<String>> {
    git::head_commit(repo)
}

fn rev(repo: &Path, r: &str) -> AppResult<Option<String>> {
    let (found, out) = query_bool(
        repo,
        &["rev-parse", "-q", "--verify", &format!("{r}^{{commit}}")],
    )?;
    Ok(found.then_some(out))
}

fn stash_top(repo: &Path) -> AppResult<Option<String>> {
    let (found, out) = query_bool(repo, &["rev-parse", "-q", "--verify", "refs/stash"])?;
    Ok(found.then_some(out))
}

fn short(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
}

/// ステージを解除する（事前ステージは拒否済みなので、HEAD の index に戻せば元どおり）。
fn unstage(repo: &Path) -> AppResult<()> {
    let args: &[&str] = if head(repo)?.is_some() {
        &["reset", "-q"]
    } else {
        &["read-tree", "--empty"]
    };
    query(repo, args).map(|_| ()).map_err(|e| {
        AppError::runtime(format!(
            "ステージの解除に失敗しました（git status で確認してください）: {}",
            e.message
        ))
    })
}

/// fetch 失敗の大まかな種別（表示用。挙動は種別に依らない）。
fn fetch_kind(stderr: &str) -> &'static str {
    let s = stderr.to_lowercase();
    let any = |ps: &[&str]| ps.iter().any(|p| s.contains(p));
    if any(&[
        "authentication",
        "permission denied",
        "could not read username",
        "could not read password",
        "403",
        "401",
        "terminal prompts disabled",
        "publickey",
    ]) {
        "auth"
    } else if any(&[
        "could not resolve",
        "connection refused",
        "timed out",
        "network is unreachable",
        "no route to host",
        "unable to access",
        "connection reset",
        "temporary failure",
    ]) {
        "network"
    } else if any(&[
        "does not appear to be a git repository",
        "not found",
        "no such file",
        "repository",
        "invalid",
    ]) {
        "config"
    } else {
        "other"
    }
}

pub fn default_message() -> String {
    format!(
        "auto: vault sync {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    )
}

/// 同期の外枠：ロック・本体・終了経路を問わない索引更新。
pub fn run(vault: &Vault, repo: &Path, no_push: bool, message: Option<&str>) -> AppResult<Output> {
    let message = match message {
        Some(m) if m.trim().is_empty() => {
            return Err(AppError::config("--message が空です"));
        }
        Some(m) => m.to_string(),
        None => default_message(),
    };

    let state = vault.state_dir();
    std::fs::create_dir_all(&state)?;
    let lock =
        FileLock::try_acquire_for(&state.join("sync.lock"), LOCK_WAIT)?.ok_or_else(|| {
            AppError::conflict(format!(
                "別の brain sync が実行中です（{} 秒待っても .brain/sync.lock を取得できません）",
                LOCK_WAIT.as_secs()
            ))
        })?;
    let result = sync(repo, no_push, &message);
    drop(lock);

    // 途中で失敗しても pull 等で作業ツリーが変わり得るため、索引が既にあれば常に増分更新する
    let refresh = index::read_path(vault, index::Db::Main)
        .is_some()
        .then(|| index::auto_refresh(vault));
    match result {
        Ok(mut out) => {
            let state = match refresh {
                Some((s, w)) => {
                    out.warnings.extend(w);
                    s
                }
                None => "none",
            };
            if let Some(o) = out.data.as_object_mut() {
                o.insert("index".into(), json!(state));
            }
            Ok(out)
        }
        Err(mut e) => {
            if let Some((s, w)) = refresh {
                e.message.push_str(&format!("（索引: {s}）"));
                for m in w {
                    eprintln!("warning: {m}");
                }
            }
            Err(e)
        }
    }
}

/// 同期先。
struct Target {
    remote: String,
    /// `refs/heads/` を除いた宛先ブランチ名。
    dest: String,
    /// `branch.<b>.remote` / `branch.<b>.merge` が明示されているか。
    upstream_configured: bool,
}

fn target_of(repo: &Path, branch: &str) -> AppResult<Option<Target>> {
    let remote =
        git::config_get(repo, &format!("branch.{branch}.remote")).filter(|r| !r.is_empty());
    let merge = git::config_get(repo, &format!("branch.{branch}.merge")).filter(|r| !r.is_empty());
    if let (Some(r), Some(m)) = (&remote, &merge) {
        if r == "." {
            return Err(AppError::config(format!(
                "branch.{branch}.remote がローカル（.）を指しているため同期できません"
            )));
        }
        let dest = m.strip_prefix("refs/heads/").ok_or_else(|| {
            AppError::config(format!(
                "branch.{branch}.merge がブランチではありません: {m}"
            ))
        })?;
        return Ok(Some(Target {
            remote: r.clone(),
            dest: dest.to_string(),
            upstream_configured: true,
        }));
    }
    let remotes = query(repo, &["remote"])?;
    if remotes.lines().any(|l| l == "origin") {
        return Ok(Some(Target {
            remote: "origin".into(),
            dest: branch.to_string(),
            upstream_configured: false,
        }));
    }
    if !remotes.trim().is_empty() {
        return Err(AppError::config(format!(
            "origin が無く、ブランチ {branch} の upstream も未設定のため同期先を決められません（git push -u <remote> {branch} で設定してください）"
        )));
    }
    Ok(None)
}

/// `refs/remotes/<remote>/HEAD` が指すブランチ名（無ければ `None`）。
fn remote_default(repo: &Path, remote: &str) -> AppResult<Option<String>> {
    let (found, out) = query_bool(
        repo,
        &["symbolic-ref", "-q", &format!("refs/remotes/{remote}/HEAD")],
    )?;
    let prefix = format!("refs/remotes/{remote}/");
    Ok(found.then(|| out.strip_prefix(&prefix).unwrap_or(&out).to_string()))
}

fn has_other_remote_refs(repo: &Path, remote: &str) -> AppResult<bool> {
    let out = query(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/remotes/{remote}/"),
        ],
    )?;
    Ok(out
        .lines()
        .any(|l| l != format!("refs/remotes/{remote}/HEAD")))
}

/// 取り込み前の検査：上流から入るパスの禁止領域（違反）とローカルファイルとの衝突。
enum Incoming {
    Ok,
    Forbidden(Vec<String>),
    Collision(Vec<String>),
}

fn inspect_incoming(repo: &Path, head_c: &str, target: &str) -> AppResult<Incoming> {
    let mb = query(repo, &["merge-base", head_c, target])?;
    let raw = git::must(
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--diff-filter=d",
            &mb,
            target,
        ],
    )?;
    let paths: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|r| !r.is_empty())
        .map(|r| String::from_utf8_lossy(r).into_owned())
        .collect();
    if paths.is_empty() {
        return Ok(Incoming::Ok);
    }
    let head_tree = git::tree_of(repo, head_c)?;
    let target_tree = git::tree_of(repo, target)?;
    let mut blobs = CatFile::spawn(repo)?;
    let mut w = Vec::new();
    let hp = check::policy_from_tree(&head_tree, &mut blobs, &mut w)?;
    let tp = check::policy_from_tree(&target_tree, &mut blobs, &mut w)?;
    let forbidden = check::forbidden_set(&[&hp, &tp]);
    let bad: Vec<String> = paths
        .iter()
        .filter(|p| check::is_forbidden(p, &forbidden))
        .cloned()
        .collect();
    if !bad.is_empty() {
        return Ok(Incoming::Forbidden(bad));
    }
    let collisions: Vec<String> = paths
        .iter()
        .filter(|p| collides(repo, &head_tree, p))
        .cloned()
        .collect();
    if !collisions.is_empty() {
        return Ok(Incoming::Collision(collisions));
    }
    Ok(Incoming::Ok)
}

/// 上流から入るパス（またはその親）が、HEAD で追跡されていないローカルの実体と重なるか。
/// 無視ファイルは fast-forward で黙って上書きされ得るため、取り込み前に止める。
fn collides(repo: &Path, head_tree: &Tree, path: &str) -> bool {
    if !head_tree.contains_key(path) && repo.join(path).symlink_metadata().is_ok() {
        return true;
    }
    let mut prefix = String::new();
    let segs: Vec<&str> = path.split('/').collect();
    for seg in &segs[..segs.len().saturating_sub(1)] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(seg);
        if let Ok(m) = repo.join(&prefix).symlink_metadata()
            && !m.is_dir()
            && !head_tree.contains_key(&prefix)
        {
            return true;
        }
    }
    false
}

struct Report {
    branch: String,
    target: Option<Target>,
    pulled: bool,
    commit: Option<String>,
    pushed: Option<String>,
    fetch_error: Option<(String, String)>,
    outgoing: usize,
}

impl Report {
    fn data(&self, result: &str, message: &str) -> Value {
        json!({
            "result": result,
            "branch": self.branch,
            "remote": self.target.as_ref().map(|t| &t.remote),
            "dest": self.target.as_ref().map(|t| format!("refs/heads/{}", t.dest)),
            "local_only": self.target.is_none(),
            "pulled": self.pulled,
            "commit": self.commit,
            "message": self.commit.as_ref().map(|_| message),
            "pushed": self.pushed.is_some(),
            "pushed_oid": self.pushed,
            "outgoing_checked": self.outgoing,
            "offline": self.fetch_error.as_ref().is_some_and(|(k, _)| k == "network"),
            "fetch_error": self.fetch_error.as_ref().map(|(k, m)| json!({"kind": k, "message": m})),
        })
    }
}

fn blocked(
    rep: &Report,
    result: &str,
    chk: Output,
    note: &str,
    mut warnings: Vec<String>,
) -> Output {
    let mut data = rep.data(result, "");
    data["check"] = chk.data;
    let mut human = chk.human;
    if !human.is_empty() && !human.ends_with('\n') {
        human.push('\n');
    }
    human.push_str(&format!("brain sync: {note}\n"));
    warnings.extend(chk.warnings);
    Output::new("sync", data, human)
        .with_code(1)
        .with_warnings(warnings)
}

fn sync(repo: &Path, no_push: bool, message: &str) -> AppResult<Output> {
    // 1. 途中停止状態・detached HEAD・未解決コンフリクト・事前ステージ
    if let Some(name) = in_progress(repo)? {
        return Err(AppError::conflict(format!(
            "Git 操作が途中で止まっています（{name}）。解決または中止してから再実行してください"
        )));
    }
    let (attached, branch) = query_bool(repo, &["symbolic-ref", "-q", "--short", "HEAD"])?;
    if !attached || branch.is_empty() {
        return Err(AppError::conflict(
            "detached HEAD です。ブランチをチェックアウトしてから再実行してください",
        ));
    }
    let conflicted = unmerged(repo)?;
    if !conflicted.is_empty() {
        return Err(AppError::conflict(format!(
            "未解決のコンフリクトがあります: {}",
            conflicted.join(", ")
        )));
    }
    if has_staged(repo)? {
        return Err(AppError::conflict(
            "ステージ済みの変更があります。brain sync は作業ツリー全体をコミットするため、先にコミットするか git restore --staged で解除してください",
        ));
    }

    let mut warnings = Vec::new();
    let mut rep = Report {
        branch: branch.clone(),
        target: target_of(repo, &branch)?,
        pulled: false,
        commit: None,
        pushed: None,
        fetch_error: None,
        outgoing: 0,
    };
    let start_head = head(repo)?;

    // 2. fetch → 同期先の確定 → 取り込み
    // base：送信範囲の起点（宛先ブランチの fetch 済み OID。空の宛先なら None）
    let mut base: Option<String> = None;
    let mut can_push = false;
    if let Some(t) = &rep.target {
        let f = run_git(repo, &["fetch", "--quiet", "--prune", &t.remote])?;
        if !f.ok() {
            let kind = fetch_kind(&f.stderr);
            warnings.push(format!(
                "リモート {} から取得できません（種別: {kind}。ローカルコミットのみ行います）: {}",
                t.remote, f.stderr
            ));
            rep.fetch_error = Some((kind.to_string(), f.stderr));
        }
        let default = remote_default(repo, &t.remote)?;
        if let Some(d) = &default
            && *d != t.dest
        {
            return Err(AppError::conflict(format!(
                "同期先 {}/{} がリモートの既定ブランチ {d} と異なるため同期しません",
                t.remote, t.dest
            )));
        }
        let tracking = rev(repo, &format!("refs/remotes/{}/{}", t.remote, t.dest))?;
        if rep.fetch_error.is_none() {
            match (&tracking, t.upstream_configured, &default) {
                (Some(_), _, Some(_)) | (Some(_), true, None) => {}
                (None, true, _) if has_other_remote_refs(repo, &t.remote)? => {
                    return Err(AppError::conflict(format!(
                        "upstream の {}/{} がリモートに見つかりません（削除された可能性）。git branch --unset-upstream するか、宛先を確認してください",
                        t.remote, t.dest
                    )));
                }
                (None, true, _) => {} // 空のリモートへの初回公開（upstream を明示済み）
                _ => {
                    return Err(AppError::config(format!(
                        "リモート {} の既定ブランチを確認できず、ブランチ {} の upstream も未設定です。git remote set-head {} --auto で既定ブランチを取得するか、初回は git push -u {} {} で宛先を明示してください",
                        t.remote, branch, t.remote, t.remote, branch
                    )));
                }
            }
            can_push = true;
            base = tracking.clone();
        }
        if let (Some(tgt), None) = (&tracking, rep.fetch_error.as_ref()) {
            match &start_head {
                None => {
                    return Err(AppError::conflict(format!(
                        "ローカルにコミットが無いまま既存のリモート {}/{} と同期することはできません（git clone を使ってください）",
                        t.remote, t.dest
                    )));
                }
                Some(h) => {
                    let (ancestor, _) = query_bool(repo, &["merge-base", "--is-ancestor", tgt, h])?;
                    if !ancestor && let Some(paths) = integrate(repo, &mut rep, h, tgt)? {
                        let mut data = rep.data("blocked_incoming", "");
                        data["forbidden_paths"] = json!(paths);
                        let human = format!(
                            "brain sync: 上流 {} に禁止領域のファイルが含まれるため取り込みません（何も変更していません）:\n{}\n",
                            short(tgt),
                            paths
                                .iter()
                                .map(|p| format!("- {p}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        );
                        return Ok(Output::new("sync", data, human)
                            .with_code(1)
                            .with_warnings(warnings));
                    }
                }
            }
        }
    }
    let after_pull = head(repo)?;
    rep.pulled = after_pull != start_head;

    // 3. ステージ → 検査 → コミット
    let add = run_git(repo, &["add", "-A", "--", ":/", EXCLUDE_STATE])?;
    if !add.ok() {
        let undo = match unstage(repo) {
            Ok(()) => String::new(),
            Err(e) => format!("（さらに {}）", e.message),
        };
        return Err(AppError::runtime(format!(
            "git add に失敗しました: {}{undo}",
            add.stderr
        )));
    }
    if has_staged(repo)? {
        let chk = match check::run_staged(repo) {
            Ok(c) => c,
            Err(e) => {
                unstage(repo)?;
                return Err(e);
            }
        };
        if chk.code != 0 {
            unstage(repo)?;
            return Ok(blocked(
                &rep,
                "blocked",
                chk,
                "検査違反のためコミットを中止し、ステージを解除しました",
                warnings,
            ));
        }
        warnings.extend(chk.warnings);
        let c = run_git(repo, &["commit", "-q", "-m", message])?;
        if !c.ok() {
            unstage(repo)?;
            return Err(AppError::runtime(format!(
                "git commit に失敗しました（ステージを解除しました）: {}{}",
                c.stderr, c.stdout
            )));
        }
        rep.commit = head(repo)?;
    }

    // 4. 送信範囲の全コミットを検査してから、検査済み OID だけを明示 refspec で push
    let mut push_failed = false;
    if let Some(t) = &rep.target
        && can_push
        && !no_push
        && let Some(checked) = head(repo)?
    {
        let range = match &base {
            Some(b) => format!("{b}..{checked}"),
            None => checked.clone(),
        };
        let ahead: usize = query(repo, &["rev-list", "--count", &range])?
            .parse()
            .map_err(|_| AppError::runtime("git rev-list --count の出力を解釈できません"))?;
        if ahead > 0 {
            let chk = check::run_outgoing(repo, base.as_deref(), &checked)?;
            rep.outgoing = ahead;
            if chk.code != 0 {
                let hint = match &base {
                    Some(b) => format!("git reset --soft {}", short(b)),
                    None => "履歴を書き換えてください".to_string(),
                };
                return Ok(blocked(
                    &rep,
                    "blocked_outgoing",
                    chk,
                    &format!(
                        "送信予定のコミットに検査違反があるため push しません（ローカルコミットは保持。修正例: {hint}）"
                    ),
                    warnings,
                ));
            }
            warnings.extend(chk.warnings);
            let refspec = format!("{checked}:refs/heads/{}", t.dest);
            let p = run_git(
                repo,
                &[
                    "push",
                    "--quiet",
                    "--no-follow-tags",
                    "--recurse-submodules=no",
                    &t.remote,
                    &refspec,
                ],
            )?;
            if p.ok() {
                rep.pushed = Some(checked);
            } else {
                push_failed = true;
                warnings.push(format!("git push に失敗しました: {}", p.stderr));
            }
        }
    }

    let result = if rep.pushed.is_some() {
        "pushed"
    } else if rep.commit.is_some() {
        "committed"
    } else if rep.pulled {
        "pulled"
    } else {
        "noop"
    };
    let code = if rep.fetch_error.is_some() || push_failed {
        4
    } else {
        0
    };

    let mut human = format!("brain sync: {result}（branch {branch}");
    match &rep.target {
        Some(t) => human.push_str(&format!(" → {}/{}", t.remote, t.dest)),
        None => human.push_str("、リモート未設定のためローカルのみ"),
    }
    human.push(')');
    if let Some(c) = &rep.commit {
        human.push_str(&format!("\n- commit {} {message}", short(c)));
    }
    if rep.pulled {
        human.push_str("\n- リモートの変更を取り込みました");
    }
    if rep.outgoing > 0 {
        human.push_str(&format!(
            "\n- 送信範囲 {} コミットを検査しました",
            rep.outgoing
        ));
    }
    if rep.target.is_some() && no_push {
        human.push_str("\n- --no-push のため push していません");
    }
    if code == 4 {
        human.push_str("\n- リモートと未同期です（原因を解消して再実行してください）");
    }
    Ok(Output::new("sync", rep.data(result, message), human)
        .with_code(code)
        .with_warnings(warnings))
}

/// 取り込み前検査 → `rebase --autostash`。失敗時は取り込み前へ戻すか、復旧情報を示す。
/// 上流に禁止領域のパスがあれば取り込まずに `Some(パス)` を返す（検査違反＝終了コード 1）。
fn integrate(
    repo: &Path,
    rep: &mut Report,
    pre: &str,
    tgt: &str,
) -> AppResult<Option<Vec<String>>> {
    match inspect_incoming(repo, pre, tgt)? {
        Incoming::Ok => {}
        Incoming::Forbidden(paths) => return Ok(Some(paths)),
        Incoming::Collision(paths) => {
            return Err(AppError::conflict(format!(
                "上流から入るファイルがローカルの未追跡・無視ファイルと衝突するため取り込みません（退避してから再実行してください）: {}",
                paths.join(", ")
            )));
        }
    }
    let stash_before = stash_top(repo)?;
    let r = run_git(repo, &["rebase", "--quiet", "--autostash", tgt])?;
    let new_stash = stash_top(repo)?.filter(|s| Some(s) != stash_before.as_ref());
    if !r.ok() {
        if in_progress(repo)?.is_some() {
            let a = run_git(repo, &["rebase", "--abort"])?;
            let restored = a.ok()
                && in_progress(repo)?.is_none()
                && head(repo)?.as_deref() == Some(pre)
                && unmerged(repo)?.is_empty();
            let left = stash_top(repo)?.filter(|s| Some(s) != stash_before.as_ref());
            if !restored || left.is_some() {
                return Err(AppError::conflict(format!(
                    "リモートとの競合を完全には元に戻せませんでした。取り込み前の HEAD: {pre}、取り込み対象: {tgt}{}。git status で確認してください: {}",
                    left.map(|s| format!("、退避（stash）: {s}"))
                        .unwrap_or_default(),
                    a.stderr
                )));
            }
            return Err(AppError::conflict(format!(
                "リモートの変更と競合したため同期を中止し、元の状態に戻しました（取り込み対象: {}）: {}",
                short(tgt),
                r.stderr
            )));
        }
        return Err(AppError::conflict(format!(
            "git rebase に失敗しました（取り込み前の HEAD: {pre}{}）: {}",
            new_stash
                .map(|s| format!("、退避（stash）: {s}"))
                .unwrap_or_default(),
            r.stderr
        )));
    }
    rep.pulled = true;
    let conflicted = unmerged(repo)?;
    // 新しい退避（stash）が残る＝autostash を作業ツリーへ戻せなかった（Git 自身の失敗の印）
    if conflicted.is_empty() && new_stash.is_none() {
        return Ok(None);
    }
    // autostash の再適用が競合：取り込み前の HEAD に戻し、退避した変更をそのまま再適用する
    let new_head = head(repo)?.unwrap_or_default();
    let Some(stash) = new_stash else {
        return Err(AppError::conflict(format!(
            "取り込み後に未解決のコンフリクトが残りました（取り込み前の HEAD: {pre}、現在: {new_head}）: {}",
            conflicted.join(", ")
        )));
    };
    let reset = run_git(repo, &["reset", "-q", "--hard", pre])?;
    let apply = if reset.ok() {
        Some(run_git(repo, &["stash", "apply", "-q", &stash])?)
    } else {
        None
    };
    let applied = apply.as_ref().is_some_and(GitRun::ok) && unmerged(repo)?.is_empty();
    if applied {
        // 退避の先頭が自分のものであることを確かめてから捨てる
        if stash_top(repo)?.as_deref() == Some(stash.as_str()) {
            let _ = run_git(repo, &["stash", "drop", "-q"]);
        }
        rep.pulled = false;
        return Err(AppError::conflict(format!(
            "未コミットの変更がリモートの変更と競合したため取り込みを取り消し、元の状態に戻しました（競合: {}、取り込み対象: {}）",
            conflicted.join(", "),
            short(tgt)
        )));
    }
    Err(AppError::conflict(format!(
        "未コミットの変更がリモートの変更と競合し、元の状態に戻せませんでした。取り込み前の HEAD: {pre}、取り込み後の HEAD: {new_head}、退避（stash）: {stash}、競合: {}。git reset --hard {pre} && git stash apply {stash} で復旧できます",
        conflicted.join(", ")
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_failures_are_classified() {
        assert_eq!(
            fetch_kind("fatal: unable to access 'https://x/': Could not resolve host: x"),
            "network"
        );
        assert_eq!(
            fetch_kind("remote: Permission denied\nfatal: Authentication failed"),
            "auth"
        );
        assert_eq!(
            fetch_kind("fatal: '/nope' does not appear to be a git repository"),
            "config"
        );
        assert_eq!(fetch_kind("something odd"), "other");
    }

    #[test]
    fn in_progress_markers_include_sequencer() {
        assert!(IN_PROGRESS.contains(&"sequencer"));
    }
}
