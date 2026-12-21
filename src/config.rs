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
    pub journal: Journal,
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
            journal: Journal::default(),
        }
    }
}

/// 人間日誌の既定パス書式（`folders.journal` 相対）。
pub const DEFAULT_DAILY_PATH: &str = "{YYYY}-{MM}/{YYYY}-{MM}-{DD}.md";

/// `[journal]`：人間日誌の配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Journal {
    /// `folders.journal` 相対の人間日誌パス書式（`{YYYY}`・`{MM}`・`{DD}` を展開）。
    pub daily_path: String,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            daily_path: DEFAULT_DAILY_PATH.into(),
        }
    }
}

impl Journal {
    /// `YYYY-MM-DD`（検証済み）から人間日誌の相対パスを展開する。
    pub fn daily_rel(&self, date: &str) -> String {
        expand_daily(&self.daily_path, &date[..4], &date[5..7], &date[8..10])
    }
}

fn expand_daily(fmt: &str, y: &str, m: &str, d: &str) -> String {
    fmt.replace("{YYYY}", y)
        .replace("{MM}", m)
        .replace("{DD}", d)
}

fn validate_daily_path(fmt: &str) -> AppResult<()> {
    let err = |why: &str| {
        AppError::config(format!(
            "journal.daily_path の値が不正です: {fmt:?}（{why}）"
        ))
    };
    if fmt.is_empty() {
        return Err(err("空です"));
    }
    if fmt.starts_with('/') || fmt.contains('\\') {
        return Err(err("先頭 / やバックスラッシュは使えません"));
    }
    if !fmt.ends_with(".md") {
        return Err(err(".md で終わる必要があります"));
    }
    for ph in ["{YYYY}", "{MM}", "{DD}"] {
        if !fmt.contains(ph) {
            return Err(err(&format!("{ph} が必要です")));
        }
    }
    let expanded = expand_daily(fmt, "2000", "01", "01");
    if expanded.contains('{') || expanded.contains('}') {
        return Err(err("使えるプレースホルダは {YYYY}・{MM}・{DD} のみです"));
    }
    if expanded
        .split('/')
        .any(|seg| seg.is_empty() || seg.starts_with('.') || seg == "..")
    {
        return Err(err("空・ドット始まり・.. のパス成分は使えません"));
    }
    if expanded
        .split('/')
        .next()
        .is_some_and(|first| crate::check::fold(first) == "events")
    {
        return Err(err("events/ はエージェントのイベント領域です"));
    }
    Ok(())
}

// 既定フォルダ名：Obsidian のサイドバーで情報の流れ順（投入→日誌→原本→知識→隔離）に並ぶ連番。
// 無番号（`inbox` 等）の既存 Vault は `[folders]` で明示指定すればそのまま動く。
pub const DEFAULT_INBOX: &str = "00-inbox";
pub const DEFAULT_JOURNAL: &str = "10-journal";
pub const DEFAULT_SOURCES: &str = "20-sources";
pub const DEFAULT_NOTES: &str = "30-notes";
pub const DEFAULT_LOCAL: &str = "90-local";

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
    pub notes: NotesDirs,
    pub sources: String,
    pub local: String,
}

impl Default for Folders {
    fn default() -> Self {
        Self {
            inbox: DEFAULT_INBOX.into(),
            journal: DEFAULT_JOURNAL.into(),
            notes: NotesDirs::default(),
            sources: DEFAULT_SOURCES.into(),
            local: DEFAULT_LOCAL.into(),
        }
    }
}

impl Folders {
    pub fn events(&self) -> String {
        format!("{}/events", self.journal)
    }
}

/// `folders.notes`：単一文字列 `"30-notes"` または配列 `["30-knowledge", "40-projects"]`。
///
/// 先頭要素が新規ノートの既定の作成先（primary）。1 件なら文字列として書き出す。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotesDirs(Vec<String>);

impl Default for NotesDirs {
    fn default() -> Self {
        Self(vec![DEFAULT_NOTES.into()])
    }
}

impl NotesDirs {
    pub fn all(&self) -> &[String] {
        &self.0
    }

    /// 新規ノートの既定の作成先（配列の先頭）。
    pub fn primary(&self) -> &str {
        self.0.first().map(String::as_str).unwrap_or(DEFAULT_NOTES)
    }

    /// 人向け表示（`a/, b/`）。
    pub fn display(&self) -> String {
        self.0
            .iter()
            .map(|d| format!("{d}/"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Serialize for NotesDirs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0.as_slice() {
            [one] => s.serialize_str(one),
            many => many.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for NotesDirs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            One(String),
            Many(Vec<String>),
        }
        match Repr::deserialize(d)
            .map_err(|_| serde::de::Error::custom("folders.notes は文字列または文字列の配列です"))?
        {
            Repr::One(s) => Ok(Self(vec![s])),
            Repr::Many(v) if v.is_empty() => {
                Err(serde::de::Error::custom("folders.notes の配列が空です"))
            }
            Repr::Many(v) => Ok(Self(v)),
        }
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
        let mut all: Vec<(&str, &String)> = vec![
            ("inbox", &f.inbox),
            ("journal", &f.journal),
            ("sources", &f.sources),
            ("local", &f.local),
        ];
        if f.notes.all().is_empty() {
            return Err(AppError::config("folders.notes が空です"));
        }
        all.extend(f.notes.all().iter().map(|n| ("notes", n)));
        for (role, name) in &all {
            validate_folder_name(role, name)?;
            // 隔離先以外の役割は、予約された隔離領域（旧・新の local 等）と重ねられない
            let reserved: Vec<String> = crate::check::RESERVED_FORBIDDEN
                .iter()
                .map(|s| s.to_string())
                .collect();
            if *role != "local" && crate::check::is_forbidden(&format!("{name}/"), &reserved) {
                return Err(AppError::config(format!(
                    "folders.{role} は予約された隔離領域の中には置けません: {name:?}"
                )));
            }
        }
        for (i, (ra, a)) in all.iter().enumerate() {
            for (rb, b) in all.iter().skip(i + 1) {
                if a == b {
                    return Err(AppError::config(format!(
                        "folders.{ra} と folders.{rb} が同じ値です: {a}"
                    )));
                }
                // notes の各要素は他フォルダ（notes 同士を含む）と親子関係にできない
                if (*ra == "notes" || *rb == "notes") && (contains(a, b) || contains(b, a)) {
                    return Err(AppError::config(format!(
                        "folders.{ra}（{a}）と folders.{rb}（{b}）が親子関係にあります"
                    )));
                }
            }
        }
        validate_daily_path(&self.journal.daily_path)?;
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

/// `parent` が `child` の祖先ディレクトリか（パス成分単位、大小・正規化は畳む）。
fn contains(parent: &str, child: &str) -> bool {
    let (p, c) = (crate::check::fold(parent), crate::check::fold(child));
    c.starts_with(&format!("{p}/"))
}

fn validate_folder_name(role: &str, name: &str) -> AppResult<()> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.starts_with('.')
        || name.ends_with('/')
        || name.contains('\\')
        || name
            .split('/')
            .any(|seg| seg.is_empty() || seg.starts_with('.'))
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
        assert!(Config::parse("[folders]\nlocal = \"30-notes\"").is_err());
        assert!(Config::parse("[secrets]\nmissing = \"maybe\"").is_err());
    }

    #[test]
    fn notes_accepts_string_or_array() {
        let one = Config::parse("[folders]\nnotes = \"30-knowledge\"").unwrap();
        assert_eq!(one.folders.notes.all(), ["30-knowledge"]);
        assert!(one.to_toml().contains("notes = \"30-knowledge\""));
        let many = Config::parse("[folders]\nnotes = [\"30-knowledge\", \"40-projects\"]").unwrap();
        assert_eq!(many.folders.notes.all(), ["30-knowledge", "40-projects"]);
        assert_eq!(many.folders.notes.primary(), "30-knowledge");
        assert_eq!(Config::parse(&many.to_toml()).unwrap(), many);
        assert!(Config::parse("[folders]\nnotes = []").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"a\", \"../b\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"a\", \"a\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"a\", \"a/b\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"00-inbox/x\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"x\", \"90-local\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"notes\", \"notes-old\"]").is_ok());
        // 途中のドット始まり成分・予約隔離領域の配下は役割判定と食い違うため拒否
        assert!(Config::parse("[folders]\nnotes = \"kb/.hidden\"").is_err());
        assert!(Config::parse("[folders]\nnotes = [\"a\", \"local/kb\"]").is_err());
        assert!(Config::parse("[folders]\nnotes = \"90-local/kb\"\nlocal = \"local\"").is_err());
        assert!(Config::parse("[folders]\ninbox = \"local\"").is_err());
        assert_eq!(Config::default().folders.notes.all(), ["30-notes"]);
        // 無番号フォルダの明示指定も引き続き有効
        let legacy = Config::parse(
            "[folders]\ninbox = \"inbox\"\njournal = \"journal\"\nnotes = \"notes\"\nsources = \"sources\"\nlocal = \"local\"",
        )
        .unwrap();
        assert_eq!(legacy.folders.local, "local");
    }

    #[test]
    fn daily_path_validation_and_expansion() {
        let c = Config::default();
        assert_eq!(c.journal.daily_rel("2026-12-21"), "2026-12/2026-12-21.md");
        let c =
            Config::parse("[journal]\ndaily_path = \"{YYYY}/{MM}/{YYYY}-{MM}-{DD}.md\"").unwrap();
        assert_eq!(c.journal.daily_rel("2026-12-21"), "2026/12/2026-12-21.md");
        for bad in [
            "",
            "/{YYYY}/{MM}/{DD}.md",
            "../{YYYY}-{MM}-{DD}.md",
            "{YYYY}-{MM}-{DD}.txt",
            "{YYYY}/{MM}/{DAY}-{DD}.md",
            "{YYYY}-{MM}.md",
            "{YYYY}//{MM}-{DD}.md",
            ".x/{YYYY}-{MM}-{DD}.md",
            "events/{YYYY}-{MM}-{DD}.md",
            "Events/{YYYY}-{MM}-{DD}.md",
            "{YYYY}\\\\{MM}-{DD}.md",
        ] {
            let toml = format!("[journal]\ndaily_path = {bad:?}");
            assert!(Config::parse(&toml).is_err(), "{bad}");
        }
    }
}
