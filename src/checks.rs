//! 宣言的機械チェック（`_brain/checks/<id>.toml`）。
//!
//! 反復した教訓の「卒業先」。シェル実行は一切行わず、`regex` クレートの正規表現と
//! frontmatter の構造検査だけで決定論的に判定する。

use crate::check::{body_bytes, fold};
use crate::error::{AppError, AppResult};
use crate::frontmatter::{Frontmatter, Parsed, parse};
use regex::Regex;
use serde::{Deserialize, Serialize};

/// 宣言的チェックの置き場所（Vault 相対、末尾 `/`）。
pub const CHECKS_DIR: &str = "_brain/checks/";

/// 凍結済み（履歴として残る）ノートの status。宣言的チェックの対象外。
const FROZEN: [&str; 2] = ["superseded", "retracted"];

/// `_brain/checks/<id>.toml` の 1 件。未知のキーは誤記による無効化を防ぐため拒否する。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckDef {
    pub id: String,
    pub description: String,
    /// 対象フォルダ接頭辞。省略時は base ポリシーの `folders.notes` 全要素。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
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
        if let Some(sc) = &self.scope
            && (sc.is_empty()
                || sc.starts_with('/')
                || sc.contains('\\')
                || sc.split('/').any(|seg| seg == "." || seg == ".."))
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

    /// `path` がこのチェックの対象範囲（scope ディレクトリ配下の `.md`）か。
    ///
    /// `scope` 省略時は `notes`（信頼済みポリシーの `folders.notes` 全要素）のいずれかの配下。
    /// 大小文字・Unicode 正規化を区別しないファイルシステムと同じ規則（NFC＋小文字化）で比較し、
    /// ディレクトリ境界を適用する（`notes/` は `notes-old/` に一致しない）。
    pub fn applies_to_path(&self, path: &str, notes: &[String]) -> bool {
        let p = fold(path);
        let under = |sc: &str| p.starts_with(&format!("{}/", fold(sc.trim_end_matches('/'))));
        p.ends_with(".md")
            && match &self.scope {
                Some(sc) => under(sc),
                None => notes.iter().any(|n| under(n)),
            }
    }
}

fn frontmatter_of(data: &[u8]) -> Result<Option<Frontmatter>, ()> {
    match parse(data) {
        Parsed::Ok { fm, .. } => Ok(Some(fm)),
        Parsed::Plain { .. } => Ok(None),
        Parsed::Broken(_) => Err(()),
    }
}

fn is_frozen(fm: Option<&Frontmatter>) -> bool {
    fm.and_then(|f| f.get_str("status"))
        .is_some_and(|s| FROZEN.contains(&s.as_str()))
}

/// 正規表現をコンパイル済みのチェック（読み込み時に 1 度だけコンパイルする）。
#[derive(Debug, Clone)]
pub struct Compiled {
    pub def: CheckDef,
    re: Option<Regex>,
}

impl Compiled {
    pub fn new(def: CheckDef) -> AppResult<Self> {
        def.validate()?;
        let re = match &def.forbid_regex {
            Some(r) => Some(
                Regex::new(r)
                    .map_err(|e| AppError::config(format!("forbid_regex が不正です: {e}")))?,
            ),
            None => None,
        };
        Ok(Self { def, re })
    }

    /// 1 ファイルを検査し、違反内容（人間向け）を返す。対象外・合格なら `None`。
    ///
    /// `base` は信頼済み base 側の同一パスの内容。凍結による除外は base に既存で本文が不変の
    /// 場合に限る（新規ノートの自己申告や、本文変更と同時の凍結では除外しない）。`note_type` は旧型・新型の
    /// いずれかが一致すれば評価する（型の書き換えで対象外へ逃げられない）。
    pub fn evaluate(
        &self,
        path: &str,
        data: &[u8],
        base: Option<&[u8]>,
        notes: &[String],
    ) -> Option<String> {
        let d = &self.def;
        if !d.applies_to_path(path, notes) {
            return None;
        }
        // 壊れた frontmatter は broken-frontmatter 側で報告する
        let fm = frontmatter_of(data).ok()?;
        let base_fm = base.map(|b| frontmatter_of(b).ok().flatten());
        // 既存ノートを本文不変のまま凍結（supersede / retract / 卒業）、または凍結済みノートの
        // メタ更新だけを除外する。新規ノートの自己申告・本文変更を伴う凍結は除外しない。
        if let Some(b) = base
            && is_frozen(fm.as_ref())
            && body_bytes(b) == body_bytes(data)
        {
            return None;
        }
        if let Some(t) = &d.note_type {
            let ty = |f: Option<&Frontmatter>| f.and_then(|f| f.get_str("type"));
            let cand_t = ty(fm.as_ref());
            let base_t = base_fm.as_ref().and_then(|f| ty(f.as_ref()));
            if cand_t.as_deref() != Some(t.as_str()) && base_t.as_deref() != Some(t.as_str()) {
                return None;
            }
        }
        let mut problems = Vec::new();
        let missing: Vec<&str> = d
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
        if let Some(re) = &self.re
            && let Some(m) = re.find(&String::from_utf8_lossy(data))
        {
            let hit: String = m.as_str().chars().take(40).collect();
            problems.push(format!("禁止パターン /{}/ に一致: {hit:?}", re.as_str()));
        }
        (!problems.is_empty()).then(|| format!("{}（{}）", d.description, problems.join("; ")))
    }
}

/// `path` が予約領域 `_brain/checks/` の配下か（大小文字・正規化の別表記を含む）。
pub fn in_checks_area(path: &str) -> bool {
    fold(path).starts_with(&fold(CHECKS_DIR))
}

/// `path` が宣言的チェックの定義ファイル（`_brain/checks/` 直下の `.toml`、正規表記のみ）か。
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

    impl Compiled {
        /// 既定ポリシー（`folders.notes = "notes"`）での評価。
        fn eval_default(&self, path: &str, data: &[u8], base: Option<&[u8]>) -> Option<String> {
            self.evaluate(path, data, base, &["notes".to_string()])
        }
    }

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
        assert_eq!(c.scope, None);
        assert!(!c.to_toml().contains("scope"));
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
        let c = Compiled::new(CheckDef::parse(OK).unwrap()).unwrap();
        let bad = "---\ntype: decision\n---\nTODO: 後で\n";
        let msg = c.eval_default("notes/a.md", bad.as_bytes(), None).unwrap();
        assert!(msg.contains("effective") && msg.contains("TODO"), "{msg}");
        let good = "---\ntype: decision\neffective: 2026-12-21\n---\n決定\n";
        assert!(
            c.eval_default("notes/a.md", good.as_bytes(), None)
                .is_none()
        );
        // type 不一致・scope 外は対象外
        let note = b"---\ntype: note\n---\nTODO\n";
        assert!(c.eval_default("notes/a.md", note, None).is_none());
        assert!(c.eval_default("inbox/a.md", bad.as_bytes(), None).is_none());
        assert!(
            c.eval_default("notes-old/a.md", bad.as_bytes(), None)
                .is_none()
        );
        // note_type 指定なしなら L0 にも適用
        let any = Compiled::new(
            CheckDef::parse("id = \"x\"\ndescription = \"d\"\nforbid_regex = \"FIXME\"").unwrap(),
        )
        .unwrap();
        assert!(any.eval_default("notes/l0.md", b"FIXME", None).is_some());
    }

    #[test]
    fn frozen_and_type_exemptions_come_from_trusted_base() {
        let c = Compiled::new(CheckDef::parse(OK).unwrap()).unwrap();
        let frozen = "---\ntype: decision\nstatus: superseded\n---\nTODO\n";
        // 候補だけが凍結を自己申告しても除外しない（新規・凍結と同時の本文変更）
        assert!(
            c.eval_default("notes/a.md", frozen.as_bytes(), None)
                .is_some()
        );
        let active = "---\ntype: decision\n---\n旧本文\n";
        assert!(
            c.eval_default("notes/a.md", frozen.as_bytes(), Some(active.as_bytes()))
                .is_some()
        );
        // base で既に凍結済みかつ本文不変なら除外（frontmatter だけの更新）
        let frozen2 = "---\ntype: decision\nstatus: superseded\nupdated: x\n---\nTODO\n";
        assert!(
            c.eval_default("notes/a.md", frozen2.as_bytes(), Some(frozen.as_bytes()))
                .is_none()
        );
        // 型の書き換え・欠落でも旧型が対象なら評価する
        let retyped = b"---\n---\nTODO\n";
        assert!(
            c.eval_default("notes/a.md", retyped, Some(active.as_bytes()))
                .is_some()
        );
        assert!(c.eval_default("notes/a.md", retyped, None).is_none());
    }

    #[test]
    fn scope_matching_folds_case_and_unicode() {
        let c = Compiled::new(CheckDef::parse(OK).unwrap()).unwrap();
        let bad = b"---\ntype: decision\n---\nTODO\n";
        assert!(c.eval_default("Notes/a.MD", bad, None).is_some());
        let nfd = Compiled::new(
            CheckDef::parse(
                "id = \"x\"\ndescription = \"d\"\nscope = \"\\u304C/\"\nforbid_regex = \"T\"",
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            nfd.eval_default("\u{304B}\u{3099}/a.md", b"T", None)
                .is_some()
        );
        assert!(in_checks_area("_Brain/Checks/x.toml"));
        assert!(!is_check_path("_Brain/Checks/x.toml"));
    }

    #[test]
    fn omitted_scope_covers_every_notes_folder() {
        let c = Compiled::new(CheckDef::parse(OK).unwrap()).unwrap();
        let bad = b"---\ntype: decision\n---\nTODO\n";
        let notes = ["30-knowledge".to_string(), "40-projects".to_string()];
        assert!(
            c.evaluate("40-projects/a/b.md", bad, None, &notes)
                .is_some()
        );
        assert!(c.evaluate("30-knowledge/x.md", bad, None, &notes).is_some());
        assert!(c.evaluate("notes/x.md", bad, None, &notes).is_none());
        let mut scoped = CheckDef::parse(OK).unwrap();
        scoped.scope = Some("40-projects/".into());
        let scoped = Compiled::new(scoped).unwrap();
        assert!(
            scoped
                .evaluate("30-knowledge/x.md", bad, None, &notes)
                .is_none()
        );
        assert!(weakened(&CheckDef::parse(OK).unwrap(), &scoped.def) == vec!["scope"]);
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
