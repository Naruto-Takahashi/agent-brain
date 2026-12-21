//! `brain reflect`：昇格（inbox → notes、反復 → スキル / 宣言的チェック）と退役の対。
//!
//! - `--prepare`：未処理 inbox・反復シグナル・現行スキル・現行チェックを固定予算のパケットにする。
//! - `--apply`：LLM が出した `{ "ops": [...] }` を Rust 側で全件検証してから適用する。
//!   ルールの卒業（`graduate_check`）は Level C として `--approve` 無しでは適用しない。

use crate::check::fold;
use crate::checks::{self, CHECKS_DIR, CheckDef, is_kebab};
use crate::error::{AppError, AppResult};
use crate::frontmatter::{FmValue, Frontmatter, Parsed, parse, render, set_keys};
use crate::note::{NOTE_TYPES, validate_title};
use crate::oplog::{self, Op, Remove, Write};
use crate::output::Output;
use crate::read::{frame_untrusted, nonce};
use crate::textnorm::est_tokens;
use crate::vault::{Role, Vault, atomic_replace, now_iso, resolve_actor, sha256_hex};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// スキルの正本（Agent Skills 標準）。
pub const SKILLS_DIR: &str = ".agents/skills";
/// スキルの昇格根拠（スキルディレクトリ内のサイドカー。SKILL.md の標準 frontmatter を汚さない）。
pub const SKILL_EVIDENCE: &str = "evidence.json";
/// `prepare` の既定予算（tok 相当）。
pub const PREPARE_BUDGET: usize = 4000;
const EXCERPT_BYTES: usize = 300;
const MAX_SIGNAL_PATHS: usize = 5;
/// 反復シグナルとみなす最小件数。
pub const SIGNAL_MIN: usize = 2;
const SIGNAL_TAGS: [&str; 2] = ["lesson", "mistake"];
const FROZEN: [&str; 2] = ["superseded", "retracted"];
const OPS_HINT: &str = "適用: brain reflect --apply --file ops.json（op: promote_inbox | promote_skill | graduate_check | retire_skill。evidence は実在 2 件以上、graduate_check は --approve 必須。承認待ちは brain reflect --approve-pending で適用）";
/// `--apply` に渡す ops JSON の最小例（4 種 op。`tags` はカンマ区切り文字列も可）。
pub const OPS_EXAMPLE: &str = r#"{"ops":[
 {"op":"promote_inbox","inbox_path":"00-inbox/<ULID>.md","title":"<ノート題>","type":"note","tags":["<主題>"],"body":"<整理した本文>"},
 {"op":"promote_skill","name":"<kebab-name>","description":"<いつ使うか 1 行>","body":"<手順>","evidence":["30-notes/<a>.md","30-notes/<b>.md"]},
 {"op":"graduate_check","id":"<kebab-id>","description":"<1 行>","note_type":"decision","forbid_regex":"\\bTODO\\b","evidence":["30-notes/<a>.md","30-notes/<b>.md"]},
 {"op":"retire_skill","name":"<kebab-name>","reason":"<理由>"}
]}"#;
/// `--apply` で承認待ちになった op の保存先（Git 管理外の派生状態）。
pub const PENDING_FILE: &str = ".brain/pending-reflect.json";
/// 退役スキルの根拠記録（Git 管理）。退役直後に同じ根拠が未処理シグナルへ復活しないようにする。
pub const RETIRED_FILE: &str = "_brain/retired.toml";

// ---------------------------------------------------------------- 収集（brief と共有）

/// 反復シグナル（同じ `pattern:` 値、または lesson/mistake タグ付きノートの同一タグ）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    pub key: String,
    pub paths: Vec<String>,
}

fn md_files(vault: &Vault, dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = vault
        .list_dir(dir)
        .into_iter()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "md") && p.is_file())
        .collect();
    out.sort();
    out
}

fn signal_sources(vault: &Vault) -> Vec<PathBuf> {
    let mut files = vault.notes_md_files();
    files.extend(event_files(vault));
    files
}

/// `journal/events/<月>/` 直下のイベント（月順・名前順）。
fn event_files(vault: &Vault) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut months: Vec<PathBuf> = vault
        .list_dir(&vault.events_dir())
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    months.sort();
    for m in months {
        files.extend(md_files(vault, &m));
    }
    files
}

/// 既存の宣言的チェック・スキルが根拠として引用済みのパス（大小・正規化を畳んだキー）。
fn cited(vault: &Vault) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for e in vault.list_dir(&vault.path(CHECKS_DIR)) {
        let rel = vault.rel(&e.path());
        if !checks::is_check_path(&rel) {
            continue;
        }
        if let Some(d) = vault.read_file(&e.path())
            && let Ok(c) = checks::parse_at(&rel, &String::from_utf8_lossy(&d))
        {
            out.extend(c.evidence.iter().map(|p| fold(p)));
        }
    }
    for e in vault.list_dir(&vault.path(SKILLS_DIR)) {
        out.extend(
            read_skill_evidence(vault, &e.path())
                .iter()
                .map(|p| fold(p)),
        );
    }
    out.extend(retired_evidence(vault).iter().map(|p| fold(p)));
    out
}

/// 退役記録の 1 件。
#[derive(Debug, Clone, serde::Serialize, Deserialize)]
struct RetiredSkill {
    name: String,
    reason: String,
    retired_at: String,
    by: String,
    #[serde(default)]
    evidence: Vec<String>,
}

#[derive(Debug, Default, serde::Serialize, Deserialize)]
struct RetiredFile {
    #[serde(default)]
    skills: Vec<RetiredSkill>,
}

fn read_retired(vault: &Vault) -> Result<RetiredFile, String> {
    match vault.read_file(&vault.path(RETIRED_FILE)) {
        None => Ok(RetiredFile::default()),
        Some(d) => toml::from_str(&String::from_utf8_lossy(&d))
            .map_err(|e| format!("{RETIRED_FILE} を解析できません: {e}")),
    }
}

/// 退役したスキルの根拠（処理済みとして扱う）。
fn retired_evidence(vault: &Vault) -> Vec<String> {
    read_retired(vault)
        .map(|f| f.skills.into_iter().flat_map(|s| s.evidence).collect())
        .unwrap_or_default()
}

fn read_skill_evidence(vault: &Vault, dir: &Path) -> Vec<String> {
    vault
        .read_file(&dir.join(SKILL_EVIDENCE))
        .and_then(|d| serde_json::from_slice::<Vec<String>>(&d).ok())
        .unwrap_or_default()
}

/// 1 ノートの反復シグナルキー（凍結済みは空）。索引（`signals` 表）と走査で共通。
pub fn signal_keys(fm: &Frontmatter) -> Vec<String> {
    if fm
        .get_str("status")
        .is_some_and(|s| FROZEN.contains(&s.as_str()))
    {
        return Vec::new();
    }
    let mut keys = BTreeSet::new();
    if let Some(pat) = fm.get_str("pattern").filter(|s| !s.trim().is_empty()) {
        keys.insert(format!("pattern:{}", pat.trim()));
    }
    let tags: Vec<String> = fm
        .get_list("tags")
        .into_iter()
        .map(|t| t.trim_start_matches('#').to_string())
        .collect();
    if tags.iter().any(|t| SIGNAL_TAGS.contains(&t.as_str())) {
        let others: Vec<&String> = tags
            .iter()
            .filter(|t| !SIGNAL_TAGS.contains(&t.as_str()))
            .collect();
        if others.is_empty() {
            keys.extend(
                tags.iter()
                    .filter(|t| SIGNAL_TAGS.contains(&t.as_str()))
                    .map(|t| format!("tag:{t}")),
            );
        }
        keys.extend(others.into_iter().map(|t| format!("tag:{t}")));
    }
    keys.into_iter().collect()
}

/// (パス, キー) の組を引用済みを除いてグループ化し、件数降順・キー昇順で返す。
fn group(
    rows: impl IntoIterator<Item = (String, String)>,
    cited: &BTreeSet<String>,
) -> Vec<Signal> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, key) in rows {
        if !cited.contains(&fold(&path)) {
            groups.entry(key).or_default().insert(path);
        }
    }
    let mut out: Vec<Signal> = groups
        .into_iter()
        .map(|(key, paths)| Signal {
            key,
            paths: paths.into_iter().collect(),
        })
        .collect();
    out.sort_by(|a, b| b.paths.len().cmp(&a.paths.len()).then(a.key.cmp(&b.key)));
    out
}

fn rows_of(vault: &Vault, files: &[PathBuf]) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for p in files {
        let Some(data) = vault.read_file(p) else {
            continue;
        };
        let Parsed::Ok { fm, .. } = parse(&data) else {
            continue;
        };
        let rel = vault.rel(p);
        rows.extend(signal_keys(&fm).into_iter().map(|k| (rel.clone(), k)));
    }
    rows
}

/// 未処理（凍結・引用済みでない）反復シグナルを全件走査で返す（`reflect --prepare` 用）。
pub fn scan_signals(vault: &Vault) -> Vec<Signal> {
    group(rows_of(vault, &signal_sources(vault)), &cited(vault))
}

/// `brief` が索引無しで読む本文の上限件数（新しいものから）。
pub const BRIEF_SCAN_CAP: usize = 200;

/// シグナル集計の出所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalSource {
    /// SQLite 索引の `signals` 表（本文を読まない）。
    Index,
    /// 索引が無いため、新しい順に上限件数だけ本文を読んだ概算。
    Scan,
}

impl SignalSource {
    pub fn label(self) -> &'static str {
        match self {
            SignalSource::Index => "index",
            SignalSource::Scan => "scan",
        }
    }
}

fn index_rows(vault: &Vault) -> Option<Vec<(String, String)>> {
    let path = crate::index::read_path(vault, crate::index::Db::Main)?;
    let conn = crate::index::open_ro(&path).ok()?;
    let mut st = conn.prepare("SELECT path, key FROM signals").ok()?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    // 索引作成後に消えたファイルは数えない（存在確認は stat のみ）
    Some(
        rows.into_iter()
            .filter(|(p, _)| vault.path(p).is_file())
            .collect(),
    )
}

/// `brief` 用の軽量集計。索引があれば `signals` 表から、無ければ新しい順に上限件数だけ読む。
///
/// どちらの経路でも Vault 全ノートの本文を読み込まない（コストをノート数に比例させない）。
pub fn brief_signals(vault: &Vault) -> (Vec<Signal>, SignalSource) {
    let cited = cited(vault);
    if let Some(rows) = index_rows(vault) {
        return (group(rows, &cited), SignalSource::Index);
    }
    let mtime = |p: &PathBuf| fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut notes = vault.notes_md_files();
    notes.sort_by_cached_key(|p| std::cmp::Reverse(mtime(p)));
    let mut events = event_files(vault);
    events.reverse(); // 新しい月・ULID 順
    let files: Vec<PathBuf> = notes
        .into_iter()
        .chain(events)
        .take(BRIEF_SCAN_CAP)
        .collect();
    (group(rows_of(vault, &files), &cited), SignalSource::Scan)
}

/// inbox の説明書き（`README.md`、大小文字無視）か。未処理エントリとして数えない。
pub fn is_inbox_readme(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("README.md"))
}

/// 未処理 inbox の Vault 相対パス（名前順、`README.md` を除く）。
pub fn inbox_files(vault: &Vault) -> Vec<String> {
    md_files(vault, &vault.inbox_dir())
        .iter()
        .filter(|p| !is_inbox_readme(p))
        .map(|p| vault.rel(p))
        .collect()
}

#[derive(Debug, Clone)]
struct Skill {
    name: String,
    description: String,
}

/// `.agents/skills/` 直下の実体ディレクトリ（symlink は数えない）。
fn skills(vault: &Vault) -> Vec<Skill> {
    let mut out: Vec<Skill> = vault
        .list_dir(&vault.path(SKILLS_DIR))
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| {
            let dir_name = e.file_name().to_string_lossy().into_owned();
            let fm = vault
                .read_file(&e.path().join("SKILL.md"))
                .and_then(|d| match parse(&d) {
                    Parsed::Ok { fm, .. } => Some(fm),
                    _ => None,
                });
            Skill {
                name: fm
                    .as_ref()
                    .and_then(|f| f.get_str("name"))
                    .unwrap_or_else(|| dir_name.clone()),
                description: fm
                    .as_ref()
                    .and_then(|f| f.get_str("description"))
                    .unwrap_or_default(),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn current_checks(vault: &Vault) -> Vec<Value> {
    let mut out = Vec::new();
    for p in vault.list_dir(&vault.path(CHECKS_DIR)) {
        let rel = vault.rel(&p.path());
        if !checks::is_check_path(&rel) {
            continue;
        }
        let text = vault
            .read_file(&p.path())
            .map(|d| String::from_utf8_lossy(&d).into_owned())
            .unwrap_or_default();
        out.push(match checks::parse_at(&rel, &text) {
            Ok(c) => json!({"id": c.id, "description": c.description}),
            Err(e) => json!({"path": rel, "error": e.message}),
        });
    }
    out.sort_by_key(|v| v.to_string());
    out
}

fn excerpt(data: &[u8]) -> String {
    let body = String::from_utf8_lossy(crate::check::body_bytes(data)).into_owned();
    let t = crate::brief::truncate_bytes(body.trim(), EXCERPT_BYTES);
    if t.len() < body.trim().len() {
        format!("{t}…")
    } else {
        t.to_string()
    }
}

// ---------------------------------------------------------------- prepare

struct Packet {
    inbox_total: usize,
    inbox: Vec<(String, String)>,
    signals: Vec<Signal>,
    skills_total: usize,
    skills: Vec<Skill>,
    checks: Vec<Value>,
}

fn render_packet(
    pk: &Packet,
    max_skills: usize,
    budget: usize,
    truncated: bool,
    ops_example: &str,
) -> Output {
    let signals_total = pk.signals.len();
    let mut human = format!("# brain reflect --prepare（予算 {budget} tok）\n\n");
    human.push_str(&format!("## 未処理 inbox（{} 件）\n", pk.inbox_total));
    for (path, framed) in &pk.inbox {
        human.push_str(&format!("- {path}\n{framed}\n"));
    }
    human.push_str("\n## 反復シグナル（2 件以上を優先）\n");
    for s in &pk.signals {
        human.push_str(&format!(
            "- {} ×{}: {}\n",
            s.key,
            s.paths.len(),
            s.paths
                .iter()
                .take(MAX_SIGNAL_PATHS)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    human.push_str(&format!(
        "\n## 現行スキル（{}/{max_skills}）\n",
        pk.skills_total
    ));
    for s in &pk.skills {
        human.push_str(&format!("- {}: {}\n", s.name, s.description));
    }
    human.push_str("\n## 現行の宣言的チェック\n");
    for c in &pk.checks {
        human.push_str(&format!(
            "- {}: {}\n",
            c["id"].as_str().or(c["path"].as_str()).unwrap_or("-"),
            c["description"]
                .as_str()
                .or(c["error"].as_str())
                .unwrap_or("")
        ));
    }
    if truncated {
        human.push_str("\n（予算超過のため一部省略）\n");
    }
    human.push_str(&format!(
        "\n{OPS_HINT}\n\n## ops の例（JSON）\n```json\n{ops_example}\n```\n"
    ));
    Output::new(
        "reflect.prepare",
        json!({
            "budget_tokens": budget,
            "truncated": truncated,
            "inbox": {
                "count": pk.inbox_total,
                "items": pk.inbox.iter().map(|(p, f)| json!({"path": p, "excerpt": f})).collect::<Vec<_>>(),
            },
            "signals": pk.signals.iter().map(|s| json!({
                "key": s.key,
                "count": s.paths.len(),
                "paths": s.paths.iter().take(MAX_SIGNAL_PATHS).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "signals_total": signals_total,
            "skills": {
                "count": pk.skills_total,
                "max": max_skills,
                "items": pk.skills.iter().map(|s| json!({"name": s.name, "description": s.description})).collect::<Vec<_>>(),
            },
            "checks": pk.checks,
            "hint": OPS_HINT,
            "ops_example": serde_json::from_str::<Value>(ops_example).unwrap_or(Value::Null),
        }),
        human,
    )
}

pub fn prepare(vault: &Vault, budget: Option<usize>, as_json: bool) -> AppResult<Output> {
    let budget = budget.unwrap_or(PREPARE_BUDGET);
    if budget == 0 {
        return Err(AppError::config("--budget は 1 以上"));
    }
    let n = nonce();
    let inbox: Vec<(String, String)> = inbox_files(vault)
        .into_iter()
        .filter_map(|rel| {
            let v = vault.read_verified(&rel).ok()?;
            Some((rel.clone(), frame_untrusted(&excerpt(&v.data), &rel, &n)))
        })
        .collect();
    let all_skills = skills(vault);
    let mut pk = Packet {
        inbox_total: inbox.len(),
        inbox,
        signals: scan_signals(vault),
        skills_total: all_skills.len(),
        skills: all_skills,
        checks: current_checks(vault),
    };
    let max = vault.config.limits.max_skills;
    let cost = |o: &Output| {
        if as_json {
            est_tokens(&o.json_string())
        } else {
            est_tokens(&o.human)
        }
    };
    // 例のパスは解決済みの [folders] に合わせる
    let ops_example = crate::init::render_template(OPS_EXAMPLE, &vault.config);
    let mut truncated = false;
    loop {
        let out = render_packet(&pk, max, budget, truncated, &ops_example);
        if cost(&out) <= budget {
            return Ok(out);
        }
        // 優先度の低い順（チェック → スキル → シグナル → inbox）に末尾から削る
        truncated = true;
        if pk.checks.pop().is_some()
            || pk.skills.pop().is_some()
            || pk.signals.pop().is_some()
            || pk.inbox.pop().is_some()
        {
            continue;
        }
        return Err(AppError::config(format!(
            "--budget {budget} ではパケットの骨格が収まりません"
        )));
    }
}

// ---------------------------------------------------------------- apply

fn default_type() -> String {
    "note".into()
}

/// `tags` は JSON 配列に加え、CLI と同じカンマ区切り文字列も受け付ける。
fn de_tags<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Tags {
        List(Vec<String>),
        Csv(String),
    }
    Ok(match Tags::deserialize(d)? {
        Tags::List(v) => v,
        Tags::Csv(s) => s
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
    })
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum OpIn {
    PromoteInbox {
        inbox_path: String,
        title: String,
        #[serde(rename = "type", default = "default_type")]
        kind: String,
        #[serde(default, deserialize_with = "de_tags")]
        tags: Vec<String>,
        body: String,
    },
    PromoteSkill {
        name: String,
        description: String,
        body: String,
        evidence: Vec<String>,
    },
    GraduateCheck {
        id: String,
        description: String,
        /// 省略時は `folders.notes` 全要素（check 時の信頼済みポリシーで解決）。
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        note_type: Option<String>,
        #[serde(default)]
        forbid_regex: Option<String>,
        #[serde(default)]
        require_frontmatter: Vec<String>,
        evidence: Vec<String>,
        #[serde(default)]
        supersede_note: Option<String>,
    },
    RetireSkill {
        name: String,
        reason: String,
    },
}

impl OpIn {
    fn name(&self) -> &'static str {
        match self {
            OpIn::PromoteInbox { .. } => "promote_inbox",
            OpIn::PromoteSkill { .. } => "promote_skill",
            OpIn::GraduateCheck { .. } => "graduate_check",
            OpIn::RetireSkill { .. } => "retire_skill",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    ops: Vec<OpIn>,
}

/// 検証済みの適用計画。
enum Plan {
    Inbox {
        inbox_rel: String,
        inbox_rev: String,
        inbox_content: String,
        note_rel: String,
        note_content: String,
        trash_rel: String,
    },
    Skill {
        name: String,
        rel: String,
        content: String,
        sidecar_rel: String,
        sidecar: String,
        exists: bool,
        evidence: Vec<String>,
    },
    Check {
        /// 入力 `ops` 内の位置（承認待ちを原文のまま保存するため）。
        index: usize,
        def: CheckDef,
        evidence: Vec<String>,
        /// （パス, 凍結後の内容, 計画時の rev）
        supersede: Option<(String, String, String)>,
    },
    Retire {
        name: String,
        reason: String,
    },
}

/// 根拠として認める役割（未処理の inbox は根拠にしない）。
const EVIDENCE_ROLES: [Role; 4] = [Role::Notes, Role::Events, Role::Journal, Role::Sources];

/// 開いたファイルの同一性キー。ハードリンク・大小文字/正規化違いの別名を同じ実体として数える。
fn file_identity(vault: &Vault, rel: &str) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = fs::metadata(vault.path(rel)) {
            return format!("inode:{}:{}", m.dev(), m.ino());
        }
    }
    let _ = vault;
    format!("path:{}", fold(rel))
}

/// 根拠パスを検証する（Vault 相対・根拠用領域の実在する通常 Markdown、実体の重複除去後 2 件以上）。
fn verify_evidence(vault: &Vault, ev: &[String]) -> Result<Vec<String>, String> {
    let mut seen: BTreeMap<String, String> = BTreeMap::new();
    for e in ev {
        let e = e.trim().trim_start_matches("./");
        if e.is_empty()
            || e.starts_with('/')
            || e.contains('\\')
            || e.split('/').any(|s| s == ".." || s == ".")
        {
            return Err(format!("evidence のパスが不正です: {e:?}"));
        }
        let v = vault
            .read_verified(e)
            .map_err(|err| format!("evidence {e}: {}", err.message))?;
        if !EVIDENCE_ROLES.contains(&v.role) {
            return Err(format!(
                "evidence {e}: {} 領域は根拠にできません（notes / journal / sources のみ）",
                v.role.label()
            ));
        }
        if let Parsed::Ok { fm, .. } = parse(&v.data)
            && fm.get_str("status").as_deref() == Some("retracted")
        {
            return Err(format!(
                "evidence {e}: status: retracted のノートは根拠にできません"
            ));
        }
        seen.entry(file_identity(vault, e))
            .or_insert_with(|| e.to_string());
    }
    if seen.len() < 2 {
        return Err(format!(
            "evidence は実在する 2 件以上が必要です（重複を除き {} 件）",
            seen.len()
        ));
    }
    let mut out: Vec<String> = seen.into_values().collect();
    out.sort();
    Ok(out)
}

fn single_line(field: &str, s: &str, max: usize) -> Result<(), String> {
    if s.trim().is_empty() || s.contains('\n') || s.contains('\r') || s.len() > max {
        return Err(format!("{field} は 1 行の非空文字列（{max}B 以内）"));
    }
    Ok(())
}

fn skill_dir(vault: &Vault, name: &str) -> PathBuf {
    vault.path(SKILLS_DIR).join(name)
}

/// 存在するなら symlink でない通常ファイルであることを確かめる。
fn regular_or_absent(vault: &Vault, p: &Path) -> Result<(), String> {
    vault.check_path(p).map_err(|e| e.message)?;
    match fs::symlink_metadata(p) {
        Ok(m) if !m.is_file() => Err(format!("通常ファイルではありません: {}", vault.rel(p))),
        _ => Ok(()),
    }
}

/// symlink ではない実体ディレクトリか（経路上の symlink も拒否）。
fn real_dir(vault: &Vault, p: &Path) -> Result<bool, String> {
    vault.check_path(p).map_err(|e| e.message)?;
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(format!("ディレクトリではありません: {}", vault.rel(p))),
        Err(_) => Ok(false),
    }
}

fn skill_md(name: &str, description: &str, body: &str) -> String {
    let fm = render(&[
        ("name", FmValue::Str(name.into())),
        ("description", FmValue::Str(description.into())),
    ]);
    format!("{fm}\n{}\n", body.trim_end_matches('\n'))
}

fn trash_dir(vault: &Vault, kind: &str) -> PathBuf {
    vault.local_dir().join("trash").join(kind)
}

fn unique_in(dir: &Path, name: &str, taken: &mut BTreeSet<PathBuf>) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && taken.insert(p.clone()) {
        return p;
    }
    let stem = Path::new(name)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = Path::new(name)
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    let p = dir.join(format!("{stem}-{}{ext}", ulid::Ulid::new()));
    taken.insert(p.clone());
    p
}

fn plan(vault: &Vault, ops: &[OpIn], by: &str) -> AppResult<Vec<Plan>> {
    let mut plans = Vec::new();
    let mut errors = Vec::new();
    let mut titles = BTreeSet::new();
    let mut inboxes = BTreeSet::new();
    let mut skill_names = BTreeSet::new();
    let mut retired = BTreeSet::new();
    let mut check_ids = BTreeSet::new();
    let mut superseded = BTreeSet::new();
    let mut taken = BTreeSet::new();
    // 既存スキル（正規化キー → 実ディレクトリ名）。大小文字を区別しない FS でも同一性を揃える
    let existing: BTreeMap<String, String> = vault
        .list_dir(&vault.path(SKILLS_DIR))
        .into_iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (fold(&n), n)
        })
        .collect();
    let dir_name = |name: &str| -> String {
        existing
            .get(&fold(name))
            .cloned()
            .unwrap_or_else(|| name.to_string())
    };
    let now = now_iso();
    for (i, op) in ops.iter().enumerate() {
        let res: Result<Plan, String> = (|| match op {
            OpIn::PromoteInbox {
                inbox_path,
                title,
                kind,
                tags,
                body,
            } => {
                let rel = inbox_path.trim().trim_start_matches("./").to_string();
                let parent = Path::new(&rel)
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned());
                if vault.role_of(&rel) != Role::Inbox
                    || parent.as_deref() != Some(vault.config.folders.inbox.as_str())
                {
                    return Err(format!(
                        "inbox_path は {}/<id>.md 形式: {rel}",
                        vault.config.folders.inbox
                    ));
                }
                if !inboxes.insert(rel.clone()) {
                    return Err(format!("同じ inbox を重複して処理しています: {rel}"));
                }
                let v = vault.read_verified(&rel).map_err(|e| e.message)?;
                validate_title(title).map_err(|e| e.message)?;
                if !NOTE_TYPES.contains(&kind.as_str()) {
                    return Err(format!("type は note|project|decision のいずれか: {kind}"));
                }
                if body.trim().is_empty() {
                    return Err("body が空です".into());
                }
                let note = vault.notes_dir().join(format!("{title}.md"));
                let note_rel = vault.rel(&note);
                if note.exists() || !titles.insert(title.clone()) {
                    return Err(format!("既に存在します: {note_rel}"));
                }
                let tags: Vec<String> = tags
                    .iter()
                    .map(|t| t.trim().trim_start_matches('#').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
                let fm = render(&[
                    ("id", FmValue::Str(ulid::Ulid::new().to_string())),
                    ("type", FmValue::Str(kind.clone())),
                    ("tags", FmValue::List(tags)),
                    (
                        "status",
                        FmValue::Str(if kind == "project" { "active" } else { "" }.into()),
                    ),
                    ("created", FmValue::Str(now.clone())),
                    ("by", FmValue::Str(by.into())),
                ]);
                let file_name = Path::new(&rel)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let trash = unique_in(&trash_dir(vault, "inbox"), &file_name, &mut taken);
                Ok(Plan::Inbox {
                    inbox_rel: rel,
                    inbox_rev: v.rev,
                    inbox_content: String::from_utf8(v.data)
                        .map_err(|_| "inbox が UTF-8 ではありません".to_string())?,
                    note_rel,
                    note_content: format!("{fm}\n{}\n", body.trim_end_matches('\n')),
                    trash_rel: vault.rel(&trash),
                })
            }
            OpIn::PromoteSkill {
                name,
                description,
                body,
                evidence,
            } => {
                if !is_kebab(name) {
                    return Err(format!("name は kebab-case（64 文字以内）: {name:?}"));
                }
                single_line("description", description, 1024)?;
                if body.trim().is_empty() {
                    return Err("body が空です".into());
                }
                if !skill_names.insert(fold(name)) {
                    return Err(format!("同じスキルを重複して昇格しています: {name}"));
                }
                let evidence = verify_evidence(vault, evidence)?;
                let dir = skill_dir(vault, &dir_name(name));
                let exists = real_dir(vault, &dir)?;
                let (md, side) = (dir.join("SKILL.md"), dir.join(SKILL_EVIDENCE));
                regular_or_absent(vault, &md)?;
                regular_or_absent(vault, &side)?;
                // 根拠は既存分と合算してサイドカーへ（引用済みシグナルを未処理扱いしない）
                let mut cited: BTreeSet<String> =
                    read_skill_evidence(vault, &dir).into_iter().collect();
                cited.extend(evidence.iter().cloned());
                let sidecar =
                    serde_json::to_string_pretty(&cited).map_err(|e| e.to_string())? + "\n";
                Ok(Plan::Skill {
                    name: name.clone(),
                    rel: vault.rel(&md),
                    content: skill_md(name, description, body),
                    sidecar_rel: vault.rel(&side),
                    sidecar,
                    exists,
                    evidence,
                })
            }
            OpIn::GraduateCheck {
                id,
                description,
                scope,
                note_type,
                forbid_regex,
                require_frontmatter,
                evidence,
                supersede_note,
            } => {
                let evidence = verify_evidence(vault, evidence)?;
                let def = CheckDef {
                    id: id.clone(),
                    description: description.clone(),
                    scope: scope.clone().filter(|s| !s.is_empty()),
                    note_type: note_type.clone().filter(|s| !s.is_empty()),
                    forbid_regex: forbid_regex.clone().filter(|s| !s.is_empty()),
                    require_frontmatter: require_frontmatter.clone(),
                    evidence: evidence.clone(),
                };
                def.validate().map_err(|e| e.message)?;
                // 生成した TOML を読み戻して同一であることを確認する（手書き整形をしない）
                let round = checks::parse_at(&def.path(), &def.to_toml()).map_err(|e| e.message)?;
                if round != def {
                    return Err("チェック定義を TOML へ正しく書き出せません".into());
                }
                if !check_ids.insert(id.clone()) {
                    return Err(format!("同じチェックを重複して卒業させています: {id}"));
                }
                let path = vault.path(&def.path());
                vault.check_path(&path).map_err(|e| e.message)?;
                if path.exists() {
                    return Err(format!("既に存在します: {}", def.path()));
                }
                let supersede = match supersede_note {
                    Some(spec) if !spec.trim().is_empty() => {
                        let t = vault.resolve_target(spec).map_err(|e| e.message)?;
                        if t.role != Role::Notes {
                            return Err(format!(
                                "supersede_note は {} のノートのみ: {}",
                                vault.config.folders.notes.display(),
                                t.rel
                            ));
                        }
                        if !superseded.insert(t.rel.clone()) {
                            return Err(format!("同じノートを重複して凍結しています: {}", t.rel));
                        }
                        let v = vault.read_verified(&t.rel).map_err(|e| e.message)?;
                        if let Parsed::Ok { fm, .. } = parse(&v.data)
                            && let Some(s) = fm.get_str("status")
                            && FROZEN.contains(&s.as_str())
                        {
                            return Err(format!("{} は status: {s} で凍結されています", t.rel));
                        }
                        let new = set_keys(
                            &v.data,
                            &[
                                ("status", Some(FmValue::Str("superseded".into()))),
                                ("graduated_to", Some(FmValue::Str(def.path()))),
                                ("updated", Some(FmValue::Str(now.clone()))),
                            ],
                        )
                        .map_err(|e| format!("frontmatter を更新できません: {e}"))?;
                        let new = String::from_utf8(new)
                            .map_err(|_| "ノートが UTF-8 ではありません".to_string())?;
                        Some((t.rel, new, v.rev))
                    }
                    _ => None,
                };
                Ok(Plan::Check {
                    index: i,
                    def,
                    evidence,
                    supersede,
                })
            }
            OpIn::RetireSkill { name, reason } => {
                if !is_kebab(name) {
                    return Err(format!("name は kebab-case（64 文字以内）: {name:?}"));
                }
                single_line("reason", reason, 1024)?;
                let actual = dir_name(name);
                if !real_dir(vault, &skill_dir(vault, &actual))? {
                    return Err(format!("スキルが見つかりません: {SKILLS_DIR}/{name}"));
                }
                if !retired.insert(fold(name)) {
                    return Err(format!("同じスキルを重複して退役させています: {name}"));
                }
                Ok(Plan::Retire {
                    name: actual,
                    reason: reason.clone(),
                })
            }
        })();
        match res {
            Ok(p) => plans.push(p),
            Err(e) => errors.push(format!("ops[{i}] {}: {e}", op.name())),
        }
    }
    if let Some(n) = skill_names.intersection(&retired).next() {
        errors.push(format!("同一バッチで昇格と退役が衝突しています: {n}"));
    }
    // One-In-One-Out：既存＋新規昇格−退役 が上限以内
    let added = skill_names
        .iter()
        .filter(|n| !existing.contains_key(*n))
        .count();
    let after = (existing.len() + added).saturating_sub(retired.len());
    let max = vault.config.limits.max_skills;
    if added > 0 && after > max {
        errors.push(format!(
            "スキル総数が上限を超えます（{after} > {max}）。同一バッチで retire_skill を含めてください（One-In-One-Out）"
        ));
    }
    if !errors.is_empty() {
        return Err(AppError::config(format!(
            "reflect --apply を拒否しました（何も適用していません）:\n- {}",
            errors.join("\n- ")
        )));
    }
    // 退役（ディレクトリ移動）は書込がすべて成功した後に行う
    plans.sort_by_key(|p| matches!(p, Plan::Retire { .. }));
    Ok(plans)
}

fn retire(vault: &Vault, name: &str) -> AppResult<String> {
    let src = skill_dir(vault, name);
    let dir = trash_dir(vault, "skills");
    vault.create_dir_all(&dir)?;
    vault.check_path(&src)?;
    // 退避先は create_dir で排他的に確保し、既存項目を上書きしない
    let stamp = chrono::Local::now().format("%Y%m%dT%H%M%S");
    let mut holder = dir.join(format!("{stamp}-{name}"));
    loop {
        match fs::create_dir(&holder) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                holder = dir.join(format!("{stamp}-{}-{name}", ulid::Ulid::new()));
            }
            Err(e) => return Err(e.into()),
        }
    }
    // 確保した空ディレクトリへの rename は置換になる（空でなければ失敗するため上書きは起きない）
    let dst = holder;
    fs::rename(&src, &dst)?;
    // connect が張った自前の相対リンクは宙吊りになるので外す
    let link = vault.path(".claude/skills").join(name);
    if vault.check_path(link.parent().unwrap_or(&link)).is_ok()
        && fs::read_link(&link).is_ok_and(|t| t == crate::connect::link_target(name))
    {
        let _ = fs::remove_file(&link);
    }
    Ok(vault.rel(&dst))
}

/// 退役スキルの根拠を `_brain/retired.toml` へ追記する（ディレクトリ移動の前に呼ぶ）。
fn record_retired(vault: &Vault, name: &str, reason: &str, by: &str) -> AppResult<()> {
    let path = vault.path(RETIRED_FILE);
    vault.check_path(&path)?;
    let mut file = read_retired(vault).map_err(AppError::config)?;
    file.skills.push(RetiredSkill {
        name: name.to_string(),
        reason: reason.to_string(),
        retired_at: now_iso(),
        by: by.to_string(),
        evidence: read_skill_evidence(vault, &skill_dir(vault, name)),
    });
    let text = toml::to_string(&file)
        .map_err(|e| AppError::runtime(format!("{RETIRED_FILE} を書き出せません: {e}")))?;
    let text = format!(
        "# brain reflect が記録する退役スキル（根拠を処理済みとして扱う）。手で編集しないでください\n{text}"
    );
    if path.exists() {
        atomic_replace(&path, text.as_bytes())
    } else {
        if let Some(parent) = path.parent() {
            vault.create_dir_all(parent)?;
        }
        crate::vault::publish_new(&path, text.as_bytes())
    }
}

/// 承認待ちの op（入力の原文）を保存する。次の `--approve-pending` で再検証して適用する。
///
/// 既存の保留は保持して追記する（同じ `op`＋`id` は新しい内容で置換。1 バッチ内の id 重複を避ける）。
fn save_pending(vault: &Vault, ops: Vec<Value>, by: &str) -> AppResult<String> {
    let path = vault.path(PENDING_FILE);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let key = |v: &Value| (v.get("op").cloned(), v.get("id").cloned());
    let mut merged: Vec<Value> = fs::read(&path)
        .ok()
        .and_then(|d| serde_json::from_slice::<Value>(&d).ok())
        .and_then(|v| v.get("ops").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    merged.retain(|old| !ops.iter().any(|new| key(new) == key(old)));
    merged.extend(ops);
    let doc = json!({"schema_version": 1, "created": now_iso(), "by": by, "ops": merged});
    crate::vault::atomic_write(
        &path,
        (serde_json::to_string_pretty(&doc).expect("json") + "\n").as_bytes(),
        None,
    )?;
    Ok(vault.rel(&path))
}

/// `brain reflect --approve-pending`：保存済みの承認待ち op だけを `--approve` 付きで再検証・適用し、
/// 成功したら保存ファイルを削除する（失敗時は保持）。
pub fn approve_pending(vault: &Vault, by: Option<&str>) -> AppResult<Output> {
    let path = vault.path(PENDING_FILE);
    let text = fs::read_to_string(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AppError::config("承認待ちの reflect はありません（`brain reflect --apply` で承認待ちが出たときに保存されます）")
        } else {
            AppError::runtime(format!("{PENDING_FILE} を読めません: {e}"))
        }
    })?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|e| AppError::config(format!("{PENDING_FILE} を解析できません: {e}")))?;
    let ops = doc.get("ops").cloned().unwrap_or(Value::Null);
    let saved_by = doc.get("by").and_then(Value::as_str).map(str::to_string);
    let input = json!({"ops": ops}).to_string();
    let mut out = apply(vault, &input, true, by.or(saved_by.as_deref()))?;
    fs::remove_file(&path)?;
    out.command = "reflect.approve_pending";
    if let Some(o) = out.data.as_object_mut() {
        o.insert("pending_file_removed".into(), json!(PENDING_FILE));
    }
    Ok(out)
}

pub fn apply(vault: &Vault, input: &str, approve: bool, by: Option<&str>) -> AppResult<Output> {
    let by = resolve_actor(by)?;
    let batch: Batch = serde_json::from_str(input)
        .map_err(|e| AppError::config(format!("ops JSON を解析できません: {e}")))?;
    if batch.ops.is_empty() {
        return Err(AppError::config("ops が空です"));
    }
    // 承認待ちを原文のまま保存するため、検証済みの同じ入力を Value としても保持する
    let raw_ops: Vec<Value> = serde_json::from_str::<Value>(input)
        .ok()
        .and_then(|v| v.get("ops").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let _lock = vault.lock("notes")?;
    let mut warnings = oplog::recover(vault)?;
    let plans = plan(vault, &batch.ops, &by)?;
    let mut pending_raw = Vec::new();
    let mut skills_changed = false;

    let mut applied = Vec::new();
    let mut pending = Vec::new();
    let mut human = String::new();
    // 同一バッチのスキル更新（SKILL.md ＋ evidence.json）は 1 つの復旧可能な操作として先にまとめて適用する
    let mut skill_writes = Vec::new();
    for p in &plans {
        if let Plan::Skill {
            rel,
            content,
            sidecar_rel,
            sidecar,
            ..
        } = p
        {
            vault.create_dir_all(vault.path(rel).parent().expect("SKILL.md has parent"))?;
            for (path, body) in [(rel, content), (sidecar_rel, sidecar)] {
                skill_writes.push(Write {
                    path: path.clone(),
                    content: body.clone(),
                    create: false,
                    expect_rev: None,
                });
            }
        }
    }
    if !skill_writes.is_empty() {
        warnings.extend(oplog::run(
            vault,
            &Op {
                kind: "reflect.promote_skill".into(),
                writes: skill_writes,
                removes: Vec::new(),
            },
        )?);
    }
    for p in plans {
        match p {
            Plan::Retire { name, reason } => {
                record_retired(vault, &name, &reason, &by)?;
                let to = retire(vault, &name)?;
                skills_changed = true;
                human.push_str(&format!("✓ retire_skill {SKILLS_DIR}/{name} → {to}\n"));
                applied.push(
                    json!({"op": "retire_skill", "name": name, "moved_to": to, "reason": reason}),
                );
            }
            Plan::Inbox {
                inbox_rel,
                inbox_rev,
                inbox_content,
                note_rel,
                note_content,
                trash_rel,
            } => {
                vault.create_dir_all(&vault.notes_dir())?;
                vault.create_dir_all(&trash_dir(vault, "inbox"))?;
                warnings.extend(oplog::run(
                    vault,
                    &Op {
                        kind: "reflect.promote_inbox".into(),
                        writes: vec![
                            Write {
                                path: note_rel.clone(),
                                content: note_content.clone(),
                                create: true,
                                expect_rev: None,
                            },
                            Write {
                                path: trash_rel.clone(),
                                content: inbox_content,
                                create: true,
                                expect_rev: None,
                            },
                        ],
                        removes: vec![Remove {
                            path: inbox_rel.clone(),
                            rev: inbox_rev,
                        }],
                    },
                )?);
                human.push_str(&format!(
                    "✓ promote_inbox {inbox_rel} → {note_rel}（退避: {trash_rel}）\n"
                ));
                applied.push(json!({
                    "op": "promote_inbox",
                    "inbox_path": inbox_rel,
                    "path": note_rel,
                    "rev": sha256_hex(note_content.as_bytes()),
                    "trashed_to": trash_rel,
                }));
            }
            Plan::Skill {
                name,
                rel,
                exists,
                evidence,
                ..
            } => {
                skills_changed = true;
                let action = if exists { "updated" } else { "created" };
                human.push_str(&format!("✓ promote_skill {rel}（{action}）\n"));
                applied.push(json!({"op": "promote_skill", "name": name, "path": rel, "action": action, "evidence": evidence}));
            }
            Plan::Check {
                index,
                def,
                evidence,
                supersede,
            } => {
                let path = def.path();
                if !approve {
                    if let Some(raw) = raw_ops.get(index) {
                        pending_raw.push(raw.clone());
                    }
                    human.push_str(&format!(
                        "… pending_approval graduate_check {path}（Level C：--approve で適用）\n"
                    ));
                    pending.push(json!({
                        "op": "graduate_check",
                        "id": def.id,
                        "path": path,
                        "supersede_note": supersede.as_ref().map(|(r, _, _)| r),
                        "evidence": evidence,
                        "reason": "ルールの卒業は Level C のため --approve が必要です",
                    }));
                    continue;
                }
                vault.create_dir_all(&vault.path(CHECKS_DIR))?;
                let mut writes = vec![Write {
                    path: path.clone(),
                    content: def.to_toml(),
                    create: true,
                    expect_rev: None,
                }];
                if let Some((rel, content, rev)) = &supersede {
                    writes.push(Write {
                        path: rel.clone(),
                        content: content.clone(),
                        create: false,
                        expect_rev: Some(rev.clone()),
                    });
                }
                warnings.extend(oplog::run(
                    vault,
                    &Op {
                        kind: "reflect.graduate_check".into(),
                        writes,
                        removes: Vec::new(),
                    },
                )?);
                let frozen = supersede.map(|(r, _, _)| r);
                human.push_str(&format!(
                    "✓ graduate_check {path}{}\n",
                    frozen
                        .as_ref()
                        .map(|r| format!("（{r} を superseded で凍結）"))
                        .unwrap_or_default()
                ));
                applied.push(json!({"op": "graduate_check", "id": def.id, "path": path, "superseded_note": frozen, "evidence": evidence}));
            }
        }
    }
    human.push_str(&format!(
        "適用 {} 件 / 承認待ち {} 件\n",
        applied.len(),
        pending.len()
    ));
    let mut data = json!({
        "applied": applied,
        "pending_approval": pending,
    });
    if !pending_raw.is_empty() {
        let saved = save_pending(vault, pending_raw, &by)?;
        human.push_str(&format!(
            "承認待ちを {saved} に保存しました（内容を確認して `brain reflect --approve-pending` で適用）\n"
        ));
        data["pending_file"] = json!(saved);
    }
    // Claude 接続済みなら、スキルの昇格・退役を .claude/skills/ のリンクへ即時反映する
    if skills_changed {
        match crate::connect::sync_claude(vault) {
            Ok(Some(sync)) => {
                warnings.extend(sync.warnings);
                data["claude_sync"] = json!({
                    "linked": sync.linked,
                    "removed_dangling": sync.removed,
                });
            }
            Ok(None) => {}
            Err(e) => warnings.push(format!(
                ".claude/skills/ を同期できません（`brain connect claude` を実行）: {}",
                e.message
            )),
        }
    }
    Ok(Output::new("reflect.apply", data, human).with_warnings(warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_readme_is_not_an_entry() {
        assert!(is_inbox_readme(Path::new("00-inbox/README.md")));
        assert!(is_inbox_readme(Path::new("00-inbox/readme.MD")));
        assert!(!is_inbox_readme(Path::new("00-inbox/01J.md")));
        assert!(!is_inbox_readme(Path::new("00-inbox/README-x.md")));
    }

    #[test]
    fn ops_schema_rejects_unknown_fields_and_ops() {
        let ok: Batch = serde_json::from_str(
            r#"{"ops":[{"op":"retire_skill","name":"a","reason":"r"},
                {"op":"promote_inbox","inbox_path":"inbox/x.md","title":"t","body":"b"}]}"#,
        )
        .unwrap();
        assert_eq!(ok.ops.len(), 2);
        assert!(matches!(&ok.ops[1], OpIn::PromoteInbox { kind, .. } if kind == "note"));
        assert!(
            serde_json::from_str::<Batch>(
                r#"{"ops":[{"op":"retire_skill","name":"a","reason":"r","x":1}]}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<Batch>(r#"{"ops":[{"op":"rm_rf","path":"/"}]}"#).is_err());
    }

    #[test]
    fn ops_example_is_a_valid_batch_with_all_ops() {
        let b: Batch = serde_json::from_str(OPS_EXAMPLE).unwrap();
        let names: Vec<&str> = b.ops.iter().map(OpIn::name).collect();
        assert_eq!(
            names,
            [
                "promote_inbox",
                "promote_skill",
                "graduate_check",
                "retire_skill"
            ]
        );
    }

    #[test]
    fn tags_accept_array_or_comma_string() {
        for tags in [r#"["a","b"]"#, r#""a, b,""#] {
            let b: Batch = serde_json::from_str(&format!(
                r#"{{"ops":[{{"op":"promote_inbox","inbox_path":"inbox/x.md","title":"t","tags":{tags},"body":"b"}}]}}"#
            ))
            .unwrap();
            assert!(matches!(&b.ops[0], OpIn::PromoteInbox { tags, .. } if tags == &["a", "b"]));
        }
    }

    #[test]
    fn skill_md_has_standard_frontmatter() {
        let s = skill_md("fix-ci", "CI: 落ちたら \"再実行\"", "手順\n");
        match parse(s.as_bytes()) {
            Parsed::Ok { fm, body } => {
                assert_eq!(fm.get_str("name").unwrap(), "fix-ci");
                assert_eq!(
                    fm.get_str("description").unwrap(),
                    "CI: 落ちたら \"再実行\""
                );
                assert_eq!(body, b"\n\xe6\x89\x8b\xe9\xa0\x86\n");
            }
            _ => panic!("{s}"),
        }
    }
}
