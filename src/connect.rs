//! `brain connect <target>`：Vault 内の `.agents/skills/`（Agent Skills 標準、SSOT）を各エージェントへ接続する。
//!
//! - `claude`：`.claude/skills/<name>` → `../../.agents/skills/<name>` の相対 symlink を張る。
//!   既存の実体ディレクトリや別の場所を指すリンクは壊さず警告して飛ばす。
//!   symlink はコミット不可（`check` の special-file）のため `.gitignore` に `.claude/skills/` を追加する。
//! - `codex` / `antigravity`：`.agents/skills/` と `AGENTS.md` をそのまま読むため、存在確認のみ。

use crate::error::{AppError, AppResult};
use crate::init::CLAUDE_MD;
use crate::output::Output;
use crate::reflect::SKILLS_DIR;
use crate::vault::{Vault, atomic_replace, publish_new};
use clap::ValueEnum;
use serde_json::json;
use std::fs;
use std::path::PathBuf;

pub const CLAUDE_SKILLS_DIR: &str = ".claude/skills";
pub const GITIGNORE_LINE: &str = ".claude/skills/";

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Claude,
    Codex,
    Antigravity,
    All,
}

/// `.claude/skills/<name>` から正本への相対リンク先。
pub fn link_target(name: &str) -> PathBuf {
    PathBuf::from(format!("../../{SKILLS_DIR}/{name}"))
}

#[cfg(unix)]
fn make_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn make_symlink(_target: &std::path::Path, _link: &std::path::Path) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "この OS では symlink 接続に未対応です",
    ))
}

/// `.gitignore` に行が無ければ追記する（既存内容は保持）。
fn ensure_gitignore(vault: &Vault, line: &str) -> AppResult<bool> {
    let path = vault.path(".gitignore");
    vault.check_path(&path)?;
    match fs::read_to_string(&path) {
        Ok(cur) => {
            if cur.lines().any(|l| l.trim() == line) {
                return Ok(false);
            }
            let sep = if cur.is_empty() || cur.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            atomic_replace(&path, format!("{cur}{sep}{line}\n").as_bytes())?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            publish_new(&path, format!("{line}\n").as_bytes())?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(true)
}

/// 公開できるスキル名（実体ディレクトリで、`SKILL.md` が通常ファイル、配下に symlink を含まない）。
///
/// symlink を含むスキルは、リンク経由で Vault 外のファイルを各エージェントへ公開し得るため除外する。
fn skill_names(vault: &Vault, warnings: &mut Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for e in vault.list_dir(&vault.path(SKILLS_DIR)) {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let md = fs::symlink_metadata(e.path().join("SKILL.md"));
        if !md.as_ref().is_ok_and(|m| m.is_file()) {
            if md.is_ok() {
                warnings.push(format!(
                    "{SKILLS_DIR}/{name}/SKILL.md が通常ファイルでないため接続しません"
                ));
            }
            continue;
        }
        let has_link = walkdir::WalkDir::new(e.path())
            .follow_links(false)
            .into_iter()
            .any(|x| x.map_or(true, |x| x.path_is_symlink()));
        if has_link {
            warnings.push(format!(
                "{SKILLS_DIR}/{name} は symlink（または読めない項目）を含むため接続しません"
            ));
            continue;
        }
        out.push(name);
    }
    out.sort();
    out
}

/// `.claude/skills/` の同期結果。
#[derive(Debug, Default)]
pub struct ClaudeSync {
    pub linked: Vec<String>,
    pub kept: Vec<String>,
    pub removed: Vec<String>,
    pub warnings: Vec<String>,
}

/// `.claude/skills/` の自前リンクを正本に合わせる（新規リンクと宙吊りリンクの除去のみ）。
fn link_skills(vault: &Vault, names: &[String]) -> AppResult<ClaudeSync> {
    let dir = vault.path(CLAUDE_SKILLS_DIR);
    vault.check_path(&dir)?;
    let mut out = ClaudeSync::default();
    for name in names {
        let link = dir.join(name);
        let want = link_target(name);
        match fs::symlink_metadata(&link) {
            Ok(m) if m.file_type().is_symlink() => {
                if fs::read_link(&link).is_ok_and(|t| t == want) {
                    out.kept.push(name.clone());
                } else {
                    out.warnings.push(format!(
                        "{CLAUDE_SKILLS_DIR}/{name} は別の場所を指すリンクのため変更しません"
                    ));
                }
            }
            Ok(_) => out.warnings.push(format!(
                "{CLAUDE_SKILLS_DIR}/{name} は実体が存在するため変更しません"
            )),
            Err(_) => {
                make_symlink(&want, &link).map_err(|e| {
                    AppError::runtime(format!("{CLAUDE_SKILLS_DIR}/{name} を作成できません: {e}"))
                })?;
                out.linked.push(name.clone());
            }
        }
    }
    // 退役済みスキルを指す自前リンク（宙吊り）だけを外す
    for e in fs::read_dir(&dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path();
        if fs::read_link(&p).is_ok_and(|t| t == link_target(&name)) && !names.contains(&name) {
            fs::remove_file(&p)?;
            out.removed.push(name);
        }
    }
    Ok(out)
}

/// Claude 接続済み（`.claude/skills/` が実体ディレクトリ）なら symlink を最新化する。
///
/// `reflect --apply` のスキル昇格・退役後に呼ぶ。`CLAUDE.md`・`.gitignore` には触れない。
/// 未接続なら `None`。
pub fn sync_claude(vault: &Vault) -> AppResult<Option<ClaudeSync>> {
    let is_real_dir = |p: PathBuf| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    if !is_real_dir(vault.path(".claude")) || !is_real_dir(vault.path(CLAUDE_SKILLS_DIR)) {
        return Ok(None);
    }
    let mut warnings = Vec::new();
    let names = skill_names(vault, &mut warnings);
    let mut sync = link_skills(vault, &names)?;
    warnings.append(&mut sync.warnings);
    sync.warnings = warnings;
    Ok(Some(sync))
}

pub fn run(vault: &Vault, target: Target) -> AppResult<Output> {
    let mut warnings = Vec::new();
    let mut hints = Vec::new();
    let mut created = Vec::new();
    let mut linked = Vec::new();
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    let mut human = String::new();

    // 正本（SSOT）
    let skills_dir = vault.path(SKILLS_DIR);
    if !skills_dir.exists() {
        vault.create_dir_all(&skills_dir)?;
        created.push(format!("{SKILLS_DIR}/"));
    }
    vault.check_path(&skills_dir)?;
    let names = skill_names(vault, &mut warnings);
    if !vault.path("AGENTS.md").is_file() {
        hints.push("AGENTS.md がありません（`brain init` で作成できます）".to_string());
    }

    if matches!(target, Target::Claude | Target::All) {
        let dir = vault.path(CLAUDE_SKILLS_DIR);
        if fs::symlink_metadata(vault.path(".claude")).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(AppError::runtime(
                ".claude が symlink のため接続を拒否します（Vault の境界を越えるため）",
            ));
        }
        vault.create_dir_all(&dir)?;
        if ensure_gitignore(vault, GITIGNORE_LINE)? {
            created.push(format!(".gitignore（{GITIGNORE_LINE} を追加）"));
        }
        let sync = link_skills(vault, &names)?;
        warnings.extend(sync.warnings);
        linked = sync.linked;
        kept = sync.kept;
        removed = sync.removed;
        let claude_md = vault.path("CLAUDE.md");
        vault.check_path(&claude_md)?;
        match fs::read_to_string(&claude_md) {
            Ok(s) if s.contains("@AGENTS.md") => {}
            Ok(_) => hints.push("CLAUDE.md に `@AGENTS.md` を追記してください".into()),
            Err(_) => {
                publish_new(&claude_md, CLAUDE_MD.as_bytes())?;
                created.push("CLAUDE.md".into());
            }
        }
        human.push_str(&format!(
            "claude: {CLAUDE_SKILLS_DIR}/ に {} 件リンク（新規 {}・既存 {}）\n",
            linked.len() + kept.len(),
            linked.len(),
            kept.len()
        ));
    }
    if matches!(target, Target::Codex | Target::All) {
        human.push_str(&format!(
            "codex: {SKILLS_DIR}/ と AGENTS.md を直接参照します\n"
        ));
    }
    if matches!(target, Target::Antigravity | Target::All) {
        human.push_str(&format!(
            "antigravity: {SKILLS_DIR}/ と AGENTS.md を直接参照します\n"
        ));
    }
    human.push_str(&format!(
        "スキル {} 件（正本: {SKILLS_DIR}/）\n",
        names.len()
    ));
    for c in &created {
        human.push_str(&format!("  + {c}\n"));
    }
    for h in &hints {
        human.push_str(&format!("  ! {h}\n"));
    }
    let target_name = match target {
        Target::Claude => "claude",
        Target::Codex => "codex",
        Target::Antigravity => "antigravity",
        Target::All => "all",
    };
    Ok(Output::new(
        "connect",
        json!({
            "target": target_name,
            "skills": names,
            "linked": linked,
            "kept": kept,
            "removed_dangling": removed,
            "created": created,
            "hints": hints,
        }),
        human,
    )
    .with_warnings(warnings))
}
