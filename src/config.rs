//! `_brain/config.toml` の読み込みと検証。

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};

pub const CONFIG_PATH: &str = "_brain/config.toml";
pub const DEFAULT_AGENTS_MD_MAX_BYTES: u64 = 4096;
pub const BRIEF_HARD_MAX: usize = 4096;
pub const BRIEF_TARGET: usize = 3072;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Config {
    pub schema_version: u32,
    pub folders: Folders,
    pub secrets: Secrets,
    pub guard: Guard,
    pub brief: Brief,
    pub isolation: Isolation,
    pub limits: Limits,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: 1,
            folders: Folders::default(),
            secrets: Secrets::default(),
            guard: Guard::default(),
            brief: Brief::default(),
            isolation: Isolation::default(),
            limits: Limits::default(),
        }
    }
}

pub const DEFAULT_MAX_SKILLS: usize = 20;

/// 自律ループの上限（スキル総数など）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Limits {
    pub max_skills: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_skills: DEFAULT_MAX_SKILLS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Folders {
    pub inbox: String,
    pub journal: String,
    pub notes: String,
    pub sources: String,
    pub local: String,
}

impl Default for Folders {
    fn default() -> Self {
        Self {
            inbox: "inbox".into(),
            journal: "journal".into(),
            notes: "notes".into(),
            sources: "sources".into(),
            local: "local".into(),
        }
    }
}

impl Folders {
    pub fn events(&self) -> String {
        format!("{}/events", self.journal)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MissingPolicy {
    #[default]
    Warn,
    Block,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Secrets {
    /// `gitleaks` 不在時の扱い。
    pub missing: MissingPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Guard {
    pub agents_md_max_bytes: u64,
}

impl Default for Guard {
    fn default() -> Self {
        Self {
            agents_md_max_bytes: DEFAULT_AGENTS_MD_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Brief {
    pub budget: usize,
}

impl Default for Brief {
    fn default() -> Self {
        Self {
            budget: BRIEF_TARGET,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum IsolationMode {
    #[default]
    Standard,
    Strict,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct Isolation {
    pub mode: IsolationMode,
    /// Strict モード時の Vault 外機密ディレクトリ。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private_dir: Option<String>,
}

impl Config {
    /// TOML 文字列から読み込み、検証する。
    pub fn parse(text: &str) -> AppResult<Self> {
        let cfg: Config = toml::from_str(text)
            .map_err(|e| AppError::config(format!("{CONFIG_PATH} の解析に失敗: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> AppResult<()> {
        if self.schema_version != 1 {
            return Err(AppError::config(format!(
                "未対応の schema_version: {}",
                self.schema_version
            )));
        }
        let f = &self.folders;
        let all = [
            ("inbox", &f.inbox),
            ("journal", &f.journal),
            ("notes", &f.notes),
            ("sources", &f.sources),
            ("local", &f.local),
        ];
        for (role, name) in all {
            validate_folder_name(role, name)?;
        }
        for (i, (ra, a)) in all.iter().enumerate() {
            for (rb, b) in all.iter().skip(i + 1) {
                if a == b {
                    return Err(AppError::config(format!(
                        "folders.{ra} と folders.{rb} が同じ値です: {a}"
                    )));
                }
            }
        }
        if self.guard.agents_md_max_bytes == 0 {
            return Err(AppError::config("guard.agents_md_max_bytes は 1 以上"));
        }
        if self.limits.max_skills == 0 {
            return Err(AppError::config("limits.max_skills は 1 以上"));
        }
        if self.brief.budget == 0 {
            return Err(AppError::config("brief.budget は 1 以上"));
        }
        if self.isolation.mode == IsolationMode::Strict && self.isolation.private_dir.is_none() {
            return Err(AppError::config(
                "isolation.mode = \"strict\" には isolation.private_dir が必要です",
            ));
        }
        Ok(())
    }

    pub fn to_toml(&self) -> String {
        toml::to_string_pretty(self).expect("config serializes")
    }
}

fn validate_folder_name(role: &str, name: &str) -> AppResult<()> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.starts_with('.')
        || name.ends_with('/')
        || name.contains('\\')
        || name
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
        || name == "_brain"
        || name.starts_with("_brain/");
    if bad {
        return Err(AppError::config(format!(
            "folders.{role} の値が不正です: {name:?}（Vault 相対の通常パスを指定）"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_roundtrip() {
        let c = Config::default();
        let parsed = Config::parse(&c.to_toml()).unwrap();
        assert_eq!(c, parsed);
    }

    #[test]
    fn empty_is_default() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn rejects_traversal_and_dupes() {
        assert!(Config::parse("[folders]\nlocal = \"../x\"").is_err());
        assert!(Config::parse("[folders]\nlocal = \"notes\"").is_err());
        assert!(Config::parse("[secrets]\nmissing = \"maybe\"").is_err());
    }
}
