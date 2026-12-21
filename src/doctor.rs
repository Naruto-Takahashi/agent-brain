//! `brain doctor`：環境・公開設定・機密境界の診断。

use crate::check::{forbidden_set, is_forbidden};
use crate::config::{CONFIG_PATH, Config, IsolationMode};
use crate::error::AppResult;
use crate::git;
use crate::output::Output;
use serde::Serialize;
use serde_json::json;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Error,
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Item {
    pub name: &'static str,
    pub status: Status,
    pub detail: String,
}

fn item(name: &'static str, status: Status, detail: impl Into<String>) -> Item {
    Item {
        name,
        status,
        detail: detail.into(),
    }
}

fn repo_visibility(repo: &Path) -> (Status, String) {
    let remotes = git::output_str(repo, &["remote", "-v"]).unwrap_or_default();
    if !remotes.contains("github.com") {
        return (
            Status::Unknown,
            "GitHub リモートが無いため公開設定は不明".into(),
        );
    }
    let Some(gh) = crate::secrets::which("gh") else {
        return (Status::Unknown, "gh が無いため公開設定は不明".into());
    };
    let out = Command::new(gh)
        .current_dir(repo)
        .args(["repo", "view", "--json", "visibility", "-q", ".visibility"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let vis = String::from_utf8_lossy(&o.stdout)
                .trim()
                .to_ascii_lowercase();
            match vis.as_str() {
                "public" => (
                    Status::Warn,
                    "リポジトリが PUBLIC です。外部脳は private リポジトリで運用してください"
                        .into(),
                ),
                "" => (Status::Unknown, "公開設定を取得できません".into()),
                other => (Status::Ok, format!("リポジトリは {other}")),
            }
        }
        _ => (
            Status::Unknown,
            "gh で公開設定を取得できません（未認証など）".into(),
        ),
    }
}

fn p_is_abs(v: &str) -> bool {
    Path::new(v).is_absolute()
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// `core.hooksPath` の設定値だけでなく、実体ディレクトリ・pre-commit の実行可否・
/// 参照先 `brain` の実在までを確かめる（Vault 移動や再インストール漏れでガードが黙って外れるのを検出）。
fn hooks_status(repo: &Path) -> (Status, String) {
    const REINSTALL: &str = "`brain hooks install` を再実行してください";
    let Some(value) = git::output_str(repo, &["config", "--get", "core.hooksPath"]) else {
        return (
            Status::Warn,
            "brain フック未設置（brain hooks install）".into(),
        );
    };
    if !value.ends_with(crate::hooks::HOOK_DIR_NAME) {
        return (
            Status::Warn,
            format!("brain フック未設置（core.hooksPath = {value}。brain hooks install）"),
        );
    }
    // Git と同じく、相対値は作業ツリーの最上位を基準に解決する
    let dir = {
        let p = Path::new(&value);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo.join(p)
        }
    };
    if !dir.is_dir() && !p_is_abs(&value) && repo.join(".git").is_file() {
        return (
            Status::Error,
            format!(
                "linked worktree では相対の core.hooksPath（{value}）が解決できず、ガードが無効です（メインの作業ツリーからコミットするか、このワークツリーで `git config --worktree core.hooksPath <絶対パス>` を設定してください）"
            ),
        );
    }
    if !dir.is_dir() {
        return (
            Status::Error,
            format!(
                "core.hooksPath の実体がありません: {}（Vault 移動などでガードが無効です。{REINSTALL}）",
                dir.display()
            ),
        );
    }
    let pre_commit = dir.join("pre-commit");
    if !is_executable(&pre_commit) {
        return (
            Status::Error,
            format!(
                "{} が無いか実行できません（{REINSTALL}）",
                pre_commit.display()
            ),
        );
    }
    let script = std::fs::read_to_string(&pre_commit).unwrap_or_default();
    let on_path = crate::secrets::which("brain");
    let fallback = crate::hooks::brain_fallback(&script);
    let brain = on_path
        .clone()
        .or_else(|| fallback.clone().filter(|p| is_executable(p)));
    let Some(brain) = brain else {
        return (
            Status::Error,
            format!(
                "pre-commit が呼ぶ brain が見つかりません（PATH に無く、予備 {} も実在しません。{REINSTALL}）",
                fallback
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "(旧形式のフック)".into())
            ),
        );
    };
    if fallback.is_none() {
        return (
            Status::Warn,
            format!("旧形式のフックです（Vault 移動で無効化され得ます。{REINSTALL}）"),
        );
    }
    if Path::new(&value).is_absolute()
        && repo
            .canonicalize()
            .ok()
            .zip(dir.canonicalize().ok())
            .is_some_and(|(r, d)| d == r.join(".git").join(crate::hooks::HOOK_DIR_NAME))
    {
        return (
            Status::Warn,
            format!(
                "core.hooksPath が絶対パスです（Vault 移動で無効化されます。{REINSTALL}）: {value}"
            ),
        );
    }
    (
        Status::Ok,
        format!(
            "brain フック設置済み（{value}、brain: {}）",
            brain.display()
        ),
    )
}

pub fn run(vault_root: &Path) -> AppResult<Output> {
    let mut items = Vec::new();

    // 設定
    let config = match std::fs::read_to_string(vault_root.join(CONFIG_PATH)) {
        Ok(text) => match Config::parse(&text) {
            Ok(c) => {
                items.push(item("config", Status::Ok, format!("{CONFIG_PATH} は妥当")));
                Some(c)
            }
            Err(e) => {
                items.push(item("config", Status::Error, e.message));
                None
            }
        },
        Err(e) => {
            items.push(item(
                "config",
                Status::Error,
                format!("{CONFIG_PATH} を読めません: {e}"),
            ));
            None
        }
    };
    let cfg = config.clone().unwrap_or_default();

    // 隔離モード
    match cfg.isolation.mode {
        IsolationMode::Standard => items.push(item(
            "isolation",
            Status::Ok,
            format!(
                "Standard モード: {}/private/ は事故防止（Git 誤コミット防止・索引除外）であり、同一 OS ユーザーのシェルからの物理隔離ではありません",
                cfg.folders.local
            ),
        )),
        IsolationMode::Strict => {
            let dir = cfg.isolation.private_dir.clone().unwrap_or_default();
            let inside = Path::new(&dir)
                .canonicalize()
                .ok()
                .zip(vault_root.canonicalize().ok())
                .is_some_and(|(d, v)| d.starts_with(v));
            items.push(if inside {
                item("isolation", Status::Error, format!("Strict モードの private_dir が Vault 内です: {dir}"))
            } else {
                item("isolation", Status::Ok, format!("Strict モード: 機密は Vault 外 {dir}"))
            });
        }
    }

    // Git
    let repo = git::toplevel(vault_root);
    match &repo {
        None => {
            items.push(item(
                "git",
                Status::Warn,
                "Git リポジトリではありません（git init 推奨）",
            ));
            items.push(item(
                "visibility",
                Status::Unknown,
                "Git リポジトリが無いため不明",
            ));
        }
        Some(r) => {
            items.push(item(
                "git",
                Status::Ok,
                format!("Git リポジトリ: {}", r.display()),
            ));
            let (st, detail) = repo_visibility(r);
            items.push(item("visibility", st, detail));

            // 追跡済み禁止パス
            let forbidden = forbidden_set(&[&cfg]);
            let tracked = git::output(r, &["ls-files", "-z"]).unwrap_or_default();
            let bad: Vec<String> = tracked
                .split(|&b| b == 0)
                .filter(|p| !p.is_empty())
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .filter(|p| is_forbidden(p, &forbidden))
                .collect();
            if bad.is_empty() {
                items.push(item("tracked-forbidden", Status::Ok, "禁止パスの追跡なし"));
            } else {
                items.push(item(
                    "tracked-forbidden",
                    Status::Error,
                    format!(
                        "禁止パスが Git 追跡済みです（git rm --cached で解除）: {}",
                        bad.join(", ")
                    ),
                ));
            }

            // フック
            let (st, detail) = hooks_status(r);
            items.push(item("hooks", st, detail));
        }
    }

    // gitleaks
    match crate::secrets::find_gitleaks() {
        Some(p) => items.push(item(
            "gitleaks",
            Status::Ok,
            format!("gitleaks: {}", p.display()),
        )),
        None => items.push(item(
            "gitleaks",
            Status::Warn,
            format!(
                "gitleaks が見つかりません（内蔵スキャナのみ、secrets.missing = {:?}）",
                cfg.secrets.missing
            ),
        )),
    }

    // optional-tools（強制依存しない任意併用ツールの検出）
    let mut optional = Vec::new();
    for tool in ["obsidian", "qmd"] {
        if let Some(p) = crate::secrets::which(tool) {
            optional.push(format!("{tool}: {}", p.display()));
        }
    }
    if optional.is_empty() {
        items.push(item(
            "optional-tools",
            Status::Ok,
            "なし（brain 単体で完結。任意で Obsidian 公式 CLI / obsidian-skills / qmd と併用可）",
        ));
    } else {
        items.push(item(
            "optional-tools",
            Status::Ok,
            format!("併用可能: {}", optional.join(", ")),
        ));
    }

    // engine.lock
    let lock = std::fs::read_to_string(vault_root.join(".brain/engine.lock")).ok();
    let locked = lock
        .as_deref()
        .and_then(|t| toml::from_str::<toml::Value>(t).ok())
        .and_then(|v| {
            v.get("version")
                .and_then(|s| s.as_str())
                .map(str::to_string)
        });
    items.push(match locked {
        Some(v) if v == env!("CARGO_PKG_VERSION") => {
            item("engine-lock", Status::Ok, format!("engine.lock = {v}"))
        }
        Some(v) => item(
            "engine-lock",
            Status::Warn,
            format!(
                "engine.lock {v} と brain {} が不一致",
                env!("CARGO_PKG_VERSION")
            ),
        ),
        None => item(
            "engine-lock",
            Status::Warn,
            ".brain/engine.lock がありません",
        ),
    });

    let has_error = items.iter().any(|i| i.status == Status::Error);
    let mut human = String::new();
    for i in &items {
        let mark = match i.status {
            Status::Ok => "ok     ",
            Status::Warn => "WARN   ",
            Status::Error => "ERROR  ",
            Status::Unknown => "unknown",
        };
        human.push_str(&format!("[{mark}] {:<18} {}\n", i.name, i.detail));
    }
    Ok(Output::new("doctor", json!({"checks": items}), human).with_code(u8::from(has_error)))
}
