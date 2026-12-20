//! Vault の解決と共通ファイル操作。

use crate::config::{CONFIG_PATH, Config};
use crate::error::{AppError, AppResult};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const VAULT_ENV: &str = "AGENT_BRAIN_VAULT";
pub const ACTOR_ENV: &str = "AGENT_BRAIN_ACTOR";

#[derive(Debug, Clone)]
pub struct Vault {
    pub root: PathBuf,
    pub config: Config,
}

impl Vault {
    /// `--vault` → カレントから上位探索 → `AGENT_BRAIN_VAULT` の順で解決する。
    pub fn resolve(explicit: Option<&Path>) -> AppResult<Self> {
        let root = resolve_root(explicit)?;
        Self::open(&root)
    }

    pub fn open(root: &Path) -> AppResult<Self> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let cfg_path = root.join(CONFIG_PATH);
        ensure_no_symlink(&root, &cfg_path)?;
        let text = fs::read_to_string(&cfg_path)
            .map_err(|e| AppError::config(format!("{} を読めません: {e}", cfg_path.display())))?;
        let config = Config::parse(&text)?;
        Ok(Self { root, config })
    }

    /// Vault 内パスの途中・末尾に symlink が無いことを確認する（役割境界の保護）。
    pub fn check_path(&self, path: &Path) -> AppResult<()> {
        ensure_no_symlink(&self.root, path)
    }

    /// symlink を辿らずにファイルを読む。symlink 経由・読取不能は `None`。
    pub fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.check_path(path).ok()?;
        fs::read(path).ok()
    }

    /// symlink を辿らずにディレクトリ直下を列挙する（symlink のエントリは除外）。
    pub fn list_dir(&self, dir: &Path) -> Vec<fs::DirEntry> {
        if self.check_path(dir).is_err() {
            return Vec::new();
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| !t.is_symlink()))
            .collect()
    }

    /// Create-only 書き込み（symlink を辿らず、原子的に公開する）。既存なら `Conflict`。
    pub fn create_new(&self, path: &Path, content: &[u8]) -> AppResult<()> {
        if let Some(parent) = path.parent() {
            self.create_dir_all(parent)?;
        }
        publish_new(path, content)
    }

    /// 新しい ULID で Create-only ファイルを作成する（衝突時は再生成）。
    pub fn create_with_ulid(
        &self,
        dir: &Path,
        render: impl Fn(&str) -> String,
    ) -> AppResult<(String, PathBuf)> {
        for _ in 0..8 {
            let id = ulid::Ulid::new().to_string();
            let path = dir.join(format!("{id}.md"));
            match self.create_new(&path, render(&id).as_bytes()) {
                Ok(()) => return Ok((id, path)),
                Err(e) if e.kind == crate::error::Kind::Conflict => continue,
                Err(e) => return Err(e),
            }
        }
        Err(AppError::runtime("ULID の生成に繰り返し失敗しました"))
    }

    /// Vault 内のディレクトリを 1 階層ずつ symlink 検査しながら作成する。
    pub fn create_dir_all(&self, dir: &Path) -> AppResult<()> {
        let rel = dir
            .strip_prefix(&self.root)
            .map_err(|_| AppError::runtime(format!("Vault 外のパスです: {}", dir.display())))?;
        let mut cur = self.root.clone();
        for comp in rel.components() {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Err(symlink_error(&cur)),
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(AppError::conflict(format!(
                        "ディレクトリではありません: {}",
                        cur.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&cur)
                    .or_else(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            Ok(())
                        } else {
                            Err(e)
                        }
                    })?,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn inbox_dir(&self) -> PathBuf {
        self.path(&self.config.folders.inbox)
    }
    pub fn journal_dir(&self) -> PathBuf {
        self.path(&self.config.folders.journal)
    }
    pub fn events_dir(&self) -> PathBuf {
        self.path(&self.config.folders.events())
    }
    pub fn notes_dir(&self) -> PathBuf {
        self.path(&self.config.folders.notes)
    }
    pub fn state_dir(&self) -> PathBuf {
        self.path(".brain")
    }

    /// Vault 相対パス（`/` 区切り）。
    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

fn has_config(dir: &Path) -> bool {
    dir.join(CONFIG_PATH).is_file()
}

fn symlink_error(p: &Path) -> AppError {
    AppError::runtime(format!(
        "symlink 経由の操作は拒否します（Vault の役割境界を越えるため）: {}",
        p.display()
    ))
}

/// `root` 配下の `path` の各成分（`root` 自身を除く）が symlink でないことを確認する。
pub fn ensure_no_symlink(root: &Path, path: &Path) -> AppResult<()> {
    let Ok(rel) = path.strip_prefix(root) else {
        return Err(AppError::runtime(format!(
            "Vault 外のパスです: {}",
            path.display()
        )));
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Err(symlink_error(&cur)),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn tmp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        ulid::Ulid::new()
    ))
}

/// 同一ディレクトリの一時ファイルへ書いてから `rename` で原子的に置換する。
/// 書込途中の内容が公開されることはない。`mode` は Unix のみ。
pub fn atomic_write(path: &Path, content: &[u8], mode: Option<u32>) -> AppResult<()> {
    let tmp = tmp_sibling(path);
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(m))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(res?)
}

/// 完成済みの内容を、既存ファイルを上書きせずに原子的に公開する（一時ファイル＋ `hard_link`）。
/// 既存なら `Conflict`。途中で失敗しても部分ファイルは公開されない。
pub fn publish_new(path: &Path, content: &[u8]) -> AppResult<()> {
    let tmp = tmp_sibling(path);
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        fs::hard_link(&tmp, path)
    })();
    let _ = fs::remove_file(&tmp);
    res.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::conflict(format!("既に存在します: {}", path.display()))
        } else {
            AppError::from(e)
        }
    })
}

pub fn resolve_root(explicit: Option<&Path>) -> AppResult<PathBuf> {
    if let Some(p) = explicit {
        if !has_config(p) {
            return Err(AppError::config(format!(
                "--vault {} に {CONFIG_PATH} がありません（brain init で初期化）",
                p.display()
            )));
        }
        return Ok(p.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur: Option<&Path> = Some(cwd.as_path());
        while let Some(d) = cur {
            if has_config(d) {
                return Ok(d.to_path_buf());
            }
            cur = d.parent();
        }
    }
    if let Some(v) = std::env::var_os(VAULT_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        if has_config(&p) {
            return Ok(p);
        }
        return Err(AppError::config(format!(
            "{VAULT_ENV}={} に {CONFIG_PATH} がありません",
            p.display()
        )));
    }
    Err(AppError::config(format!(
        "Vault が見つかりません（--vault 指定、上位ディレクトリの {CONFIG_PATH}、{VAULT_ENV} のいずれも無し）"
    )))
}

/// `by` の検証：`human` | `agent:<name>` | `bot:<name>`。
pub fn resolve_actor(by: Option<&str>) -> AppResult<String> {
    let env = std::env::var(ACTOR_ENV).ok().filter(|s| !s.is_empty());
    let actor = by
        .map(str::to_string)
        .or(env)
        .unwrap_or_else(|| "human".to_string());
    let valid_name = |n: &str| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let ok = actor == "human"
        || actor
            .strip_prefix("agent:")
            .or_else(|| actor.strip_prefix("bot:"))
            .is_some_and(valid_name);
    if !ok {
        return Err(AppError::config(format!(
            "--by の値が不正です: {actor:?}（human | agent:<name> | bot:<name>）"
        )));
    }
    Ok(actor)
}

/// 本文テキストを引数または stdin（`-` / 省略時）から取得する。
pub fn read_text_arg(text: &[String]) -> AppResult<String> {
    let joined = text.join(" ");
    let s = if joined.is_empty() || joined == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| AppError::runtime(format!("stdin を読めません: {e}")))?;
        buf
    } else {
        joined
    };
    let trimmed = s.trim_end_matches(['\n', '\r']).to_string();
    if trimmed.trim().is_empty() {
        return Err(AppError::config("本文が空です"));
    }
    Ok(trimmed)
}

/// 現在時刻（TZ 付き ISO-8601、秒精度）。
pub fn now_iso() -> String {
    chrono::Local::now()
        .format("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn validate_date(s: &str) -> AppResult<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == s)
        .ok_or_else(|| AppError::config(format!("日付が不正です（YYYY-MM-DD）: {s}")))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actor_validation() {
        assert_eq!(resolve_actor(Some("human")).unwrap(), "human");
        assert!(resolve_actor(Some("agent:claude")).is_ok());
        assert!(resolve_actor(Some("bot:mobile-1")).is_ok());
        assert!(resolve_actor(Some("agent:")).is_err());
        assert!(resolve_actor(Some("someone")).is_err());
        assert!(resolve_actor(Some("agent:a b")).is_err());
    }

    #[test]
    fn date_validation() {
        assert!(validate_date("2026-12-21").is_ok());
        assert!(validate_date("2026-2-1").is_err());
        assert!(validate_date("2026-02-30").is_err());
    }
}
