//! 宣言的機械チェック（`_brain/checks/<id>.toml`）。
//!
//! 反復した教訓の「卒業先」。シェル実行は一切行わず、`regex` クレートの正規表現と
//! frontmatter の構造検査だけで決定論的に判定する。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{Parsed, parse};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// 宣言的チェックの置き場所（Vault 相対、末尾 `/`）。
pub const CHECKS_DIR: &str = "_brain/checks/";

/// 凍結済み（履歴として残る）ノートの status。宣言的チェックの対象外。
const FROZEN: [&str; 2] = ["superseded", "retracted"];

fn default_scope() -> String {
    "notes/".into()
}

/// `_brain/checks/<id>.toml` の 1 件。未知のキーは誤記による無効化を防ぐため拒否する。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckDef {
    pub id: String,
    pub description: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forbid_regex: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_frontmatter: Vec<String>,
    /// 卒業の根拠（`reflect` が処理済みシグナルの判定に使う。検査内容には影響しない）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

/// kebab-case（`a-z0-9` と単一ハイフン、最大 64 文字）。スキル名・チェック ID で共通。
pub fn is_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

impl CheckDef {
    /// TOML を解析して検証する。
    pub fn parse(text: &str) -> AppResult<Self> {
        let c: CheckDef =
            toml::from_str(text).map_err(|e| AppError::config(format!("TOML 解析失敗: {e}")))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> AppResult<()> {
        if !is_kebab(&self.id) {
            return Err(AppError::config(format!(
                "id は kebab-case（a-z0-9 と -、64 文字以内）: {:?}",
                self.id
            )));
        }
        if self.description.trim().is_empty() || self.description.contains('\n') {
            return Err(AppError::config("description は 1 行の非空文字列"));
        }
        let sc = &self.scope;
        if sc.is_empty()
            || sc.starts_with('/')
            || sc.contains('\\')
            || sc.split('/').any(|seg| seg == "." || seg == "..")
        {
            return Err(AppError::config(format!(
                "scope は Vault 相対のフォルダ接頭辞: {sc:?}"
            )));
        }
        if self.forbid_regex.is_none() && self.require_frontmatter.is_empty() {
            return Err(AppError::config(
                "forbid_regex と require_frontmatter の少なくとも一方が必要です",
            ));
        }
        if let Some(r) = &self.forbid_regex {
            Regex::new(r).map_err(|e| AppError::config(format!("forbid_regex が不正です: {e}")))?;
        }
        if self
            .require_frontmatter
            .iter()
            .any(|k| k.trim().is_empty() || k.contains('\n'))
        {
            return Err(AppError::config("require_frontmatter に空のキーがあります"));
        }
        Ok(())
    }

    /// 期待される配置パス。
    pub fn path(&self) -> String {
        format!("{CHECKS_DIR}{}.toml", self.id)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("check serializes")
    }

    /// `path` がこのチェックの対象範囲（scope 配下の `.md`）か。
    pub fn applies_to_path(&self, path: &str) -> bool {
        path.ends_with(".md") && path.starts_with(self.scope.as_str())
    }

    /// 1 ファイルを検査し、違反内容（人間向け）を返す。対象外・合格なら `None`。
    pub fn evaluate(&self, path: &str, data: &[u8]) -> Option<String> {
        if !self.applies_to_path(path) {
            return None;
        }
        let fm = match parse(data) {
            Parsed::Ok { fm, .. } => Some(fm),
            Parsed::Plain { .. } => None,
            // 壊れた frontmatter は broken-frontmatter 側で報告する
            Parsed::Broken(_) => return None,
        };
        if let Some(f) = &fm
            && f.get_str("status")
                .is_some_and(|s| FROZEN.contains(&s.as_str()))
        {
            return None;
        }
        if let Some(t) = &self.note_type
            && fm.as_ref().and_then(|f| f.get_str("type")).as_deref() != Some(t.as_str())
        {
            return None;
        }
        let mut problems = Vec::new();
        let missing: Vec<&str> = self
            .require_frontmatter
            .iter()
            .filter(|k| {
                fm.as_ref().is_none_or(|f| {
                    !f.map
                        .contains_key(serde_yaml_ng::Value::String((*k).clone()))
                })
            })
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            problems.push(format!("必須 frontmatter 不足: {}", missing.join(", ")));
        }
        if let Some(r) = &self.forbid_regex
            && let Ok(re) = Regex::new(r)
            && let Some(m) = re.find(&String::from_utf8_lossy(data))
        {
            let hit: String = m.as_str().chars().take(40).collect();
            problems.push(format!("禁止パターン /{r}/ に一致: {hit:?}"));
        }
        (!problems.is_empty()).then(|| format!("{}（{}）", self.description, problems.join("; ")))
    }
}

/// `path` が宣言的チェックの定義ファイル（`_brain/checks/` 直下の `.toml`）か。
pub fn is_check_path(path: &str) -> bool {
    path.strip_prefix(CHECKS_DIR)
        .is_some_and(|rest| rest.ends_with(".toml") && !rest.contains('/'))
}

/// 定義ファイルを解析し、ファイル名と `id` の一致まで検証する。
pub fn parse_at(path: &str, text: &str) -> AppResult<CheckDef> {
    let c = CheckDef::parse(text)?;
    if c.path() != path {
        return Err(AppError::config(format!(
            "id {:?} とファイル名が一致しません（{} であるべき）",
            c.id,
            c.path()
        )));
    }
    Ok(c)
}

/// 旧定義から新定義への変更で、検査が緩む（厳格化と証明できない）項目。
///
/// `description`・`evidence` の変更と `require_frontmatter` への追加だけを無承認で許す。
pub fn weakened(old: &CheckDef, new: &CheckDef) -> Vec<&'static str> {
    let mut out = Vec::new();
    if old.id != new.id {
        out.push("id");
    }
    if old.scope != new.scope {
        out.push("scope");
    }
    if old.note_type != new.note_type {
        out.push("note_type");
    }
    if old.forbid_regex != new.forbid_regex {
        out.push("forbid_regex");
    }
    if !old
        .require_frontmatter
        .iter()
        .all(|k| new.require_frontmatter.contains(k))
    {
        out.push("require_frontmatter");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
id = "no-todo-in-decisions"
description = "decision ノートに未解決の TODO を残さない"
note_type = "decision"
forbid_regex = "\\bTODO\\b"
require_frontmatter = ["effective"]
"#;

    #[test]
    fn parse_validates_schema() {
        let c = CheckDef::parse(OK).unwrap();
        assert_eq!(c.scope, "notes/");
        assert_eq!(CheckDef::parse(&c.to_toml()).unwrap(), c);
        // 未知キー（誤記）・不正 regex・ルール無し・不正 id は拒否
        assert!(CheckDef::parse(&format!("{OK}forbid_regx = \"x\"\n")).is_err());
        assert!(CheckDef::parse("id = \"a\"\ndescription = \"d\"\nforbid_regex = \"(\"").is_err());
        assert!(CheckDef::parse("id = \"a\"\ndescription = \"d\"\n").is_err());
        assert!(
            CheckDef::parse("id = \"A_b\"\ndescription = \"d\"\nforbid_regex = \"x\"").is_err()
        );
        assert!(
            CheckDef::parse(
                "id = \"a\"\ndescription = \"d\"\nforbid_regex = \"x\"\nscope = \"../\""
            )
            .is_err()
        );
        assert!(parse_at("_brain/checks/other.toml", OK).is_err());
        assert!(parse_at("_brain/checks/no-todo-in-decisions.toml", OK).is_ok());
    }

    #[test]
    fn evaluate_filters_and_reports() {
        let c = CheckDef::parse(OK).unwrap();
        let bad = "---\ntype: decision\n---\nTODO: 後で\n";
        let msg = c.evaluate("notes/a.md", bad.as_bytes()).unwrap();
        assert!(msg.contains("effective") && msg.contains("TODO"), "{msg}");
        let good = "---\ntype: decision\neffective: 2026-12-21\n---\n決定\n";
        assert!(c.evaluate("notes/a.md", good.as_bytes()).is_none());
        // type 不一致・scope 外・凍結済みは対象外
        assert!(
            c.evaluate("notes/a.md", b"---\ntype: note\n---\nTODO\n")
                .is_none()
        );
        assert!(c.evaluate("inbox/a.md", bad.as_bytes()).is_none());
        let frozen = "---\ntype: decision\nstatus: superseded\n---\nTODO\n";
        assert!(c.evaluate("notes/a.md", frozen.as_bytes()).is_none());
        // note_type 指定なしなら L0 にも適用
        let any =
            CheckDef::parse("id = \"x\"\ndescription = \"d\"\nforbid_regex = \"FIXME\"").unwrap();
        assert!(any.evaluate("notes/l0.md", b"FIXME").is_some());
    }

    #[test]
    fn weakening_detection() {
        let old = CheckDef::parse(OK).unwrap();
        let mut stricter = old.clone();
        stricter.description = "変更".into();
        stricter.require_frontmatter.push("by".into());
        assert!(weakened(&old, &stricter).is_empty());
        let mut looser = old.clone();
        looser.forbid_regex = Some("\\bTODO!\\b".into());
        looser.require_frontmatter.clear();
        assert_eq!(
            weakened(&old, &looser),
            vec!["forbid_regex", "require_frontmatter"]
        );
    }

    #[test]
    fn kebab() {
        assert!(is_kebab("a-b-1"));
        for bad in ["", "-a", "a-", "a--b", "A", "a_b", "あ"] {
            assert!(!is_kebab(bad), "{bad}");
        }
        assert!(is_check_path("_brain/checks/a.toml"));
        assert!(!is_check_path("_brain/checks/x/a.toml"));
        assert!(!is_check_path("_brain/checks/a.md"));
    }
}
