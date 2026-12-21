//! `brain check`：純粋関数ゲート `check(base_tree, candidate_tree, policy_at_base)`。
//!
//! 現在時刻・ネットワーク・DB・未ステージ作業ツリーに依存しない。ポリシーと gitleaks
//! 設定は常に base（`HEAD`）側から読む。

use crate::checks::{self, CHECKS_DIR, Compiled};
use crate::config::MissingPolicy;
use crate::config::{CONFIG_PATH, Config};
use crate::error::{AppError, AppResult};
use crate::frontmatter::{Parsed, Split, parse, split};
use crate::git::{self, BlobSource, CatFile};
use crate::output::Output;
use crate::secrets::{self, GitleaksResult};
use serde::Serialize;
use serde_json::json;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// 予約された禁止パス（ディレクトリは末尾 `/`）。
pub const RESERVED_FORBIDDEN: [&str; 4] = [
    "local/",
    "90-local/",
    ".brain/",
    ".claude/settings.local.json",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub mode: String,
    pub oid: String,
}

impl Entry {
    /// 通常ファイル（blob）か。symlink（120000）・gitlink（160000）は含まない。
    pub fn is_regular(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

pub type Tree = BTreeMap<String, Entry>;

/// `check` に渡す検査コンテキスト。
pub struct Ctx<'a> {
    /// 比較元（base）のポリシー。
    pub policy: &'a Config,
    /// 範囲検査で全コミットに適用する、信頼済みの範囲開始時ポリシー。
    pub floor: Vec<&'a Config>,
    /// 保護設定の変更・削除を明示承認済みか。
    pub approve_policy_change: bool,
    /// 範囲検査で全コミットに追加適用する、範囲開始時の宣言的チェック。
    pub floor_checks: Vec<Arc<Compiled>>,
    /// 定義のコンパイル結果キャッシュ（範囲検査で共有）。
    pub cache: Option<&'a RefCell<CheckCache>>,
}

impl<'a> Ctx<'a> {
    pub fn new(policy: &'a Config) -> Self {
        Self {
            policy,
            floor: Vec::new(),
            approve_policy_change: approve_from_env(),
            floor_checks: Vec::new(),
            cache: None,
        }
    }

    fn all(&self) -> Vec<&'a Config> {
        std::iter::once(self.policy)
            .chain(self.floor.iter().copied())
            .collect()
    }
}

/// 保護設定の変更を承認する環境変数。
/// テンプレート置き場（Templater `{{...}}`・Zotero Integration の Nunjucks `{% ... %}` を含む）。
/// frontmatter 構文・ID 重複の検査だけを免除し、機密・禁止パス・特殊ファイル検査は従来どおり適用する。
pub const TEMPLATES_DIR: &str = "_brain/templates";

/// `path` が `_brain/templates/` 配下か（大小文字・正規化の別表記を含む）。
pub fn is_template_path(path: &str) -> bool {
    let (p, d) = (fold(path), fold(TEMPLATES_DIR));
    p.starts_with(&format!("{d}/"))
}

pub const APPROVE_POLICY_ENV: &str = "AGENT_BRAIN_APPROVE_POLICY_CHANGE";
/// 同義の短縮名（どちらか一方が `1` なら承認）。
pub const APPROVE_POLICY_ENV_ALIAS: &str = "BRAIN_ALLOW_POLICY_CHANGE";

fn approve_from_env() -> bool {
    [APPROVE_POLICY_ENV, APPROVE_POLICY_ENV_ALIAS]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "1"))
}

/// 保護領域・スキャナの必須性を弱める設定差分（フィールド名）。
pub fn weakened(old: &Config, new: &Config) -> Vec<&'static str> {
    use crate::config::MissingPolicy::{Block, Warn};
    let mut out = Vec::new();
    let (o, n) = (&old.folders, &new.folders);
    for (name, a, b) in [
        ("folders.sources", &o.sources, &n.sources),
        ("folders.inbox", &o.inbox, &n.inbox),
        ("folders.journal", &o.journal, &n.journal),
        ("folders.local", &o.local, &n.local),
    ] {
        if a != b {
            out.push(name);
        }
    }
    if !removed_notes(old, new).is_empty() {
        out.push("folders.notes");
    }
    if old.secrets.missing == Block && new.secrets.missing == Warn {
        out.push("secrets.missing");
    }
    if new.guard.agents_md_max_bytes > old.guard.agents_md_max_bytes {
        out.push("guard.agents_md_max_bytes");
    }
    out
}

/// 新ポリシーで外れる `folders.notes` 要素（大小・正規化を畳んで比較）。
///
/// 要素の削除は宣言的チェック（scope 省略時）の対象を狭める。追加・並べ替えは緩和ではない。
pub fn removed_notes<'a>(old: &'a Config, new: &Config) -> Vec<&'a str> {
    let kept: BTreeSet<String> = new.folders.notes.all().iter().map(|d| fold(d)).collect();
    old.folders
        .notes
        .all()
        .iter()
        .filter(|d| !kept.contains(&fold(d)))
        .map(String::as_str)
        .collect()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Violation {
    pub rule: Cow<'static, str>,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl Violation {
    pub fn new(rule: impl Into<Cow<'static, str>>, path: &str, message: impl Into<String>) -> Self {
        Self {
            rule: rule.into(),
            path: path.to_string(),
            message: message.into(),
            commit: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub violations: Vec<Violation>,
    pub warnings: Vec<String>,
}

/// 大文字小文字・Unicode 正規化（NFC/NFD）を区別しないファイルシステム（macOS APFS 等）でも
/// 予約名と一致するよう、NFC 正規化＋小文字化したキーで比較する。
pub(crate) fn fold(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    s.nfc().collect::<String>().to_lowercase()
}

fn under(path: &str, dir: &str) -> bool {
    let (path, dir) = (fold(path), fold(dir.trim_end_matches('/')));
    path == dir || path.starts_with(&format!("{dir}/"))
}

/// 禁止パス集合（予約領域＋旧新ポリシーの local の和集合）。
pub fn forbidden_set(policies: &[&Config]) -> Vec<String> {
    let mut set: BTreeSet<String> = RESERVED_FORBIDDEN.iter().map(|s| s.to_string()).collect();
    for p in policies {
        set.insert(format!("{}/", p.folders.local.trim_end_matches('/')));
    }
    set.into_iter().collect()
}

pub fn is_forbidden(path: &str, forbidden: &[String]) -> bool {
    forbidden.iter().any(|f| {
        if f.ends_with('/') {
            under(path, f)
        } else {
            fold(path) == fold(f)
        }
    })
}

/// base tree からポリシーを読む（無ければ内蔵既定、壊れていれば既定＋警告）。
pub fn policy_from_tree(
    tree: &Tree,
    blobs: &mut dyn BlobSource,
    warnings: &mut Vec<String>,
) -> AppResult<Config> {
    let Some(e) = tree.get(CONFIG_PATH) else {
        return Ok(Config::default());
    };
    if !e.is_regular() {
        warnings.push(format!(
            "base の {CONFIG_PATH} が通常ファイルでない（mode {}）ため内蔵既定ポリシーを使用",
            e.mode
        ));
        return Ok(Config::default());
    }
    let data = blobs.read(&e.oid)?;
    match Config::parse(&String::from_utf8_lossy(&data)) {
        Ok(c) => Ok(c),
        Err(err) => {
            warnings.push(format!(
                "base の {CONFIG_PATH} が不正なため内蔵既定ポリシーを使用: {err}"
            ));
            Ok(Config::default())
        }
    }
}

fn frontmatter_id(data: &[u8]) -> Option<String> {
    match parse(data) {
        Parsed::Ok { fm, .. } => fm.get_str("id").filter(|s| !s.is_empty()),
        _ => None,
    }
}

/// 先頭 YAML 境界直後〜末尾の生バイト（frontmatter 無しならファイル全体）。
pub fn body_bytes(data: &[u8]) -> &[u8] {
    match split(data) {
        Split::Some { body, .. } => body,
        Split::None { body } => body,
        Split::Unterminated => data,
    }
}

/// 定義ファイル（パス・OID）単位のコンパイル結果キャッシュ（範囲検査で全コミットに共有）。
pub type CheckCache = HashMap<(String, String), Result<Arc<Compiled>, String>>;

/// 定義ファイルを厳密に読む（UTF-8 不正・スキーマ不正・正規表現不正はエラー文字列）。
fn load_def(
    path: &str,
    e: &Entry,
    blobs: &mut dyn BlobSource,
    cache: &mut CheckCache,
) -> AppResult<Result<Arc<Compiled>, String>> {
    let key = (path.to_string(), e.oid.clone());
    if let Some(r) = cache.get(&key) {
        return Ok(r.clone());
    }
    let data = blobs.read(&e.oid)?;
    let r = match std::str::from_utf8(&data) {
        Err(_) => Err("UTF-8 ではありません".to_string()),
        Ok(text) => checks::parse_at(path, text)
            .and_then(Compiled::new)
            .map(Arc::new)
            .map_err(|err| err.message),
    };
    cache.insert(key, r.clone());
    Ok(r)
}

/// 読み込んだ定義（有効なもの, 不正なものの `(パス, 理由)`）。
pub type LoadedChecks = (Vec<Arc<Compiled>>, Vec<(String, String)>);

/// tree の `_brain/checks/*.toml` を読む。不正な定義は `(パス, 理由)` として別に返す。
pub fn checks_from_tree(
    tree: &Tree,
    blobs: &mut dyn BlobSource,
    cache: &mut CheckCache,
) -> AppResult<LoadedChecks> {
    let mut ok = Vec::new();
    let mut bad = Vec::new();
    for (p, e) in tree {
        if !checks::is_check_path(p) || !e.is_regular() {
            continue;
        }
        match load_def(p, e, blobs, cache)? {
            Ok(c) => ok.push(c),
            Err(err) => bad.push((p.clone(), err)),
        }
    }
    Ok((ok, bad))
}

/// 候補側の宣言的チェック定義の追加・変更・削除を検査する（削除・緩和は要承認）。
fn check_definitions(
    base: &Tree,
    cand: &Tree,
    ctx: &Ctx,
    blobs: &mut dyn BlobSource,
    cache: &mut CheckCache,
    v: &mut Vec<Violation>,
) -> AppResult<()> {
    let approve = ctx.approve_policy_change;
    let in_area = |t: &Tree| -> Vec<String> {
        t.keys()
            .filter(|p| checks::in_checks_area(p))
            .cloned()
            .collect()
    };
    for p in in_area(base) {
        if !cand.contains_key(&p) && checks::is_check_path(&p) && !approve {
            v.push(Violation::new(
                "check-deleted",
                &p,
                format!("宣言的チェックは削除できません（承認は {APPROVE_POLICY_ENV}=1）"),
            ));
        }
    }
    for p in in_area(cand) {
        let e = &cand[&p];
        let old = base.get(&p);
        if old == Some(e) || !e.is_regular() {
            continue;
        }
        if !p.starts_with(CHECKS_DIR) {
            v.push(Violation::new(
                "check-invalid",
                &p,
                format!("予約領域 {CHECKS_DIR} の別表記（大小文字・正規化違い）は使えません"),
            ));
            continue;
        }
        if !checks::is_check_path(&p) {
            v.push(Violation::new(
                "check-invalid",
                &p,
                format!("{CHECKS_DIR} 直下には <id>.toml のみ配置できます"),
            ));
            continue;
        }
        let new = match load_def(&p, e, blobs, cache)? {
            Ok(c) => c,
            Err(err) => {
                v.push(Violation::new("check-invalid", &p, err));
                continue;
            }
        };
        let Some(old) = old.filter(|o| o.is_regular()) else {
            continue; // 新規追加は許可
        };
        let Ok(old) = load_def(&p, old, blobs, cache)? else {
            continue; // 壊れた旧定義の修復は許可
        };
        let weak = checks::weakened(&old.def, &new.def);
        if !weak.is_empty() && !approve {
            v.push(Violation::new(
                "check-weakened",
                &p,
                format!(
                    "宣言的チェックの緩和には明示承認が必要です: {}（承認は {APPROVE_POLICY_ENV}=1）",
                    weak.join(", ")
                ),
            ));
        }
    }
    Ok(())
}

/// 純粋関数ゲート。
pub fn check(base: &Tree, cand: &Tree, ctx: &Ctx, blobs: &mut dyn BlobSource) -> AppResult<Report> {
    let mut report = Report::default();
    let v = &mut report.violations;
    let policy = ctx.policy;

    let changed: Vec<&String> = cand
        .iter()
        .filter(|(p, e)| base.get(*p) != Some(*e))
        .map(|(p, _)| p)
        .collect();
    let changed_set: BTreeSet<&String> = changed.iter().copied().collect();
    // blob を読める変更（symlink・gitlink は内容検査の対象にしない）
    let regular: Vec<&String> = changed
        .iter()
        .copied()
        .filter(|p| cand[*p].is_regular())
        .collect();

    // 0. 通常ファイル以外（symlink・gitlink）は Vault に入れない。
    for p in &changed {
        let e = &cand[*p];
        if !e.is_regular() {
            v.push(Violation::new(
                "special-file",
                p,
                format!(
                    "symlink / gitlink（mode {}）はコミットできません（通常ファイルのみ）",
                    e.mode
                ),
            ));
        }
    }

    // 候補側の設定（変更時のみ）：和集合計算と妥当性。
    let mut cand_policy: Option<Config> = None;
    match (base.get(CONFIG_PATH), cand.get(CONFIG_PATH)) {
        (Some(_), None) if !ctx.approve_policy_change => v.push(Violation::new(
            "config-deleted",
            CONFIG_PATH,
            format!("{CONFIG_PATH} は削除できません（既定値への後退を防ぐ。承認は {APPROVE_POLICY_ENV}=1）"),
        )),
        (b, Some(e)) if b != Some(e) && e.is_regular() => {
            let data = blobs.read(&e.oid)?;
            match Config::parse(&String::from_utf8_lossy(&data)) {
                Ok(c) => {
                    // 旧保護フォルダに既存エントリを残したまま改名すると、次回から保護が外れる。
                    // 承認でも免除しない（移動すれば削除違反になるため、実質は残置の禁止）。
                    for (role, old, new) in [
                        ("sources", &policy.folders.sources, &c.folders.sources),
                        ("inbox", &policy.folders.inbox, &c.folders.inbox),
                        (
                            "journal/events",
                            &policy.folders.events(),
                            &c.folders.events(),
                        ),
                    ] {
                        if old != new && base.keys().any(|p| under(p, old)) {
                            v.push(Violation::new(
                                "protected-folder-orphaned",
                                CONFIG_PATH,
                                format!(
                                    "既存エントリが残る保護フォルダ {role}（{old}/）は改名できません（保護が外れる）"
                                ),
                            ));
                        }
                    }
                    let mut weak = weakened(policy, &c);
                    // 既存エントリの無い notes 要素（初回コミットの内蔵既定 `notes` 等）を外すのは緩和ではない
                    if !removed_notes(policy, &c)
                        .iter()
                        .any(|d| base.keys().any(|p| under(p, d)))
                    {
                        weak.retain(|w| *w != "folders.notes");
                    }
                    if !weak.is_empty() && !ctx.approve_policy_change {
                        v.push(Violation::new(
                            "policy-weakened",
                            CONFIG_PATH,
                            format!(
                                "保護設定の変更には明示承認が必要です: {}（承認は {APPROVE_POLICY_ENV}=1）",
                                weak.join(", ")
                            ),
                        ));
                    }
                    cand_policy = Some(c);
                }
                Err(err) => v.push(Violation::new("config-invalid", CONFIG_PATH, err.message)),
            }
        }
        _ => {}
    }
    let mut policies = ctx.all();
    if let Some(c) = &cand_policy {
        policies.push(c);
    }
    let forbidden = forbidden_set(&policies);

    // 1. 禁止パス混入
    for p in &changed {
        if is_forbidden(p, &forbidden) {
            v.push(Violation::new(
                "forbidden-path",
                p,
                "禁止領域（ローカル隔離・キャッシュ・個人設定）のファイルはコミットできません",
            ));
        }
    }

    // 1b. 大文字小文字・Unicode 正規化の違いだけで衝突するパス
    let mut folded: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for p in cand.keys() {
        folded.entry(fold(p)).or_default().push(p);
    }
    for paths in folded.values().filter(|ps| ps.len() > 1) {
        for p in paths.iter().filter(|p| changed_set.contains(*p)) {
            v.push(Violation::new(
                "path-collision",
                p,
                "大文字小文字・Unicode 正規化だけが異なるパスが共存しています（大小・正規化無視のファイルシステムで衝突）",
            ));
        }
    }

    // 2. 内蔵シークレットスキャン（変更 blob）
    for p in &regular {
        let data = blobs.read(&cand[*p].oid)?;
        let r = secrets::scan_report(&data);
        for f in r.findings {
            v.push(Violation::new(
                "secret",
                p,
                format!("{} を検出（{} 行目、値は伏字）", f.rule, f.line),
            ));
        }
        if let Some(note) = r.limited {
            report.warnings.push(format!("{p}: {note}"));
        }
    }
    let v = &mut report.violations;

    // 3. 原本・追記専用領域の保護（base と範囲開始時ポリシーのフォルダで判定）
    let mut protectors: Vec<&Config> = Vec::new();
    for pol in ctx.all() {
        if !protectors.iter().any(|q| q.folders == pol.folders) {
            protectors.push(pol);
        }
    }
    for pol in protectors {
        protect(&pol.folders, base, cand, blobs, v)?;
    }

    // 4a. 構文破壊（変更された .md）
    for p in regular
        .iter()
        .filter(|p| p.ends_with(".md") && !is_template_path(p))
    {
        let data = blobs.read(&cand[*p].oid)?;
        if let Parsed::Broken(reason) = parse(&data) {
            v.push(Violation::new("broken-frontmatter", p, reason));
        }
    }

    // 4b. 候補 tree 全体での重複 ID
    let mut ids: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for (p, e) in cand
        .iter()
        .filter(|(p, e)| e.is_regular() && p.ends_with(".md"))
    {
        if is_forbidden(p, &forbidden) || is_template_path(p) {
            continue;
        }
        let data = blobs.read(&e.oid)?;
        if let Some(id) = frontmatter_id(&data) {
            ids.entry(id).or_default().push(p);
        }
    }
    for (id, paths) in &ids {
        if paths.len() < 2 || !paths.iter().any(|p| changed_set.contains(p)) {
            continue;
        }
        for p in paths.iter().filter(|p| changed_set.contains(*p)) {
            let others: Vec<&str> = paths
                .iter()
                .filter(|o| *o != p)
                .map(|s| s.as_str())
                .collect();
            v.push(Violation::new(
                "duplicate-id",
                p,
                format!("id {id} が重複しています（{}）", others.join(", ")),
            ));
        }
    }

    // 5. AGENTS.md 予算
    if let Some(e) = cand.get("AGENTS.md")
        && e.is_regular()
        && changed_set.contains(&"AGENTS.md".to_string())
    {
        let size = blobs.read(&e.oid)?.len() as u64;
        let max = policy.guard.agents_md_max_bytes;
        if size > max {
            v.push(Violation::new(
                "agents-md-budget",
                "AGENTS.md",
                format!("AGENTS.md が予算超過です（{size}B > {max}B）"),
            ));
        }
    }

    // 6. 宣言的チェック：定義の変更検査と、base（初回は candidate）側定義の適用
    let mut local_cache = CheckCache::new();
    let mut shared = ctx.cache.map(|c| c.borrow_mut());
    let cache: &mut CheckCache = match shared.as_deref_mut() {
        Some(c) => c,
        None => &mut local_cache,
    };
    check_definitions(base, cand, ctx, blobs, cache, v)?;
    let source = if base.is_empty() { cand } else { base };
    let (mut defs, bad) = checks_from_tree(source, blobs, cache)?;
    // 信頼済み（base）の定義が壊れたまま残る候補は保護が外れるためブロックする（修復・削除は別途検査）
    if !base.is_empty() {
        for (p, err) in bad {
            if cand.get(&p) == base.get(&p) {
                v.push(Violation::new(
                    "check-invalid",
                    &p,
                    format!("信頼済みの宣言的チェックが不正なままです（修復が必要）: {err}"),
                ));
            }
        }
    }
    for c in &ctx.floor_checks {
        if !defs.iter().any(|d| d.def == c.def) {
            defs.push(c.clone());
        }
    }
    drop(shared);
    // scope 省略のチェックは信頼済みポリシー（base・範囲開始時）と妥当な候補設定の notes 全要素の
    // 和集合に適用する（候補で追加・置換した新フォルダにも及ぶ。和集合なので狭まらない）。
    let mut notes: Vec<String> = Vec::new();
    for pol in ctx.all().into_iter().chain(cand_policy.as_ref()) {
        for d in pol.folders.notes.all() {
            if !notes.contains(d) {
                notes.push(d.clone());
            }
        }
    }
    for p in regular.iter().filter(|p| !is_forbidden(p, &forbidden)) {
        if !defs.iter().any(|d| d.def.applies_to_path(p, &notes)) {
            continue;
        }
        let data = blobs.read(&cand[*p].oid)?;
        let base_data = match base.get(*p) {
            Some(e) if e.is_regular() => Some(blobs.read(&e.oid)?),
            _ => None,
        };
        for d in &defs {
            if let Some(msg) = d.evaluate(p, &data, base_data.as_deref(), &notes) {
                v.push(Violation::new(format!("custom-check:{}", d.def.id), p, msg));
            }
        }
    }

    // 複数ポリシーの適用で同一の違反が重なった場合は 1 件にまとめる。
    let mut seen = BTreeSet::new();
    v.retain(|x| seen.insert((x.rule.clone(), x.path.clone(), x.message.clone())));

    Ok(report)
}

/// 原本（sources/）の不変・削除禁止と、inbox/ ・ journal/events/ の Create-only を検査する。
///
/// - inbox/ の削除（処理済みの片付け）は許容する。
/// - journal/events/ は削除・改名（旧パスの消失）も違反。
fn protect(
    folders: &crate::config::Folders,
    base: &Tree,
    cand: &Tree,
    blobs: &mut dyn BlobSource,
    v: &mut Vec<Violation>,
) -> AppResult<()> {
    let events = folders.events();
    let (src, inbox) = (&folders.sources, &folders.inbox);
    for (p, be) in base {
        let ce = cand.get(p);
        if under(p, &folders.sources) {
            let Some(ce) = ce else {
                v.push(Violation::new(
                    "source-deleted",
                    p,
                    format!("{src}/ の原本は削除できません"),
                ));
                continue;
            };
            if ce.mode != be.mode {
                v.push(Violation::new(
                    "source-modified",
                    p,
                    format!("{src}/ 原本のモード変更は禁止です"),
                ));
            }
            if ce.oid == be.oid || !ce.is_regular() || !be.is_regular() {
                continue;
            }
            if p.ends_with(".md") {
                let old = blobs.read(&be.oid)?;
                let new = blobs.read(&ce.oid)?;
                if frontmatter_id(&old) != frontmatter_id(&new) {
                    v.push(Violation::new(
                        "source-modified",
                        p,
                        format!("{src}/ 原本の id は変更できません"),
                    ));
                }
                let (ho, hn) = (
                    crate::vault::sha256_hex(body_bytes(&old)),
                    crate::vault::sha256_hex(body_bytes(&new)),
                );
                if ho != hn {
                    v.push(Violation::new(
                        "source-modified",
                        p,
                        format!(
                            "{src}/ 原本の本文は改変できません（sha256 {}… → {}…）",
                            &ho[..12],
                            &hn[..12]
                        ),
                    ));
                }
            } else {
                v.push(Violation::new(
                    "source-modified",
                    p,
                    format!("{src}/ の添付は改変できません"),
                ));
            }
        } else if under(p, &events) {
            match ce {
                None => v.push(Violation::new(
                    "append-only-deleted",
                    p,
                    format!("{events}/ の既存イベントは削除・改名できません（Create-only）"),
                )),
                Some(ce) if ce != be => v.push(Violation::new(
                    "append-only-modified",
                    p,
                    format!(
                        "{inbox}/ と {events}/ は Create-only です（既存ファイルの改変は禁止）"
                    ),
                )),
                Some(_) => {}
            }
        } else if under(p, &folders.inbox)
            && let Some(ce) = ce
            && ce != be
        {
            v.push(Violation::new(
                "append-only-modified",
                p,
                format!("{inbox}/ と {events}/ は Create-only です（既存ファイルの改変は禁止）"),
            ));
        }
    }
    Ok(())
}

/// tree から通常ファイルだけを読む。symlink・gitlink は解釈不能として `None`（警告付き）。
fn blob_of(
    tree: &Tree,
    path: &str,
    blobs: &mut dyn BlobSource,
    warnings: &mut Vec<String>,
) -> AppResult<Option<Vec<u8>>> {
    match tree.get(path) {
        Some(e) if e.is_regular() => Ok(Some(blobs.read(&e.oid)?)),
        Some(e) => {
            warnings.push(format!(
                "base の {path} が通常ファイルでない（mode {}）ため無視します",
                e.mode
            ));
            Ok(None)
        }
        None => Ok(None),
    }
}

enum GitleaksState {
    Clean,
    Leaks,
    Missing,
}

fn gitleaks_step(
    repo: &Path,
    mode_args: &[String],
    base: &Tree,
    policy: &Config,
    blobs: &mut dyn BlobSource,
    report: &mut Report,
) -> AppResult<GitleaksState> {
    let Some(bin) = secrets::find_gitleaks() else {
        match policy.secrets.missing {
            MissingPolicy::Warn => report.warnings.push(
                "gitleaks が見つかりません（内蔵スキャナのみで検査、secrets.missing = \"warn\"）"
                    .into(),
            ),
            MissingPolicy::Block => report.violations.push(Violation::new(
                "gitleaks-missing",
                "",
                "gitleaks が見つかりません（secrets.missing = \"block\"）",
            )),
        }
        return Ok(GitleaksState::Missing);
    };
    let cfg = blob_of(base, ".gitleaks.toml", blobs, &mut report.warnings)?;
    let ign = blob_of(base, ".gitleaksignore", blobs, &mut report.warnings)?;
    match secrets::run_gitleaks(&bin, repo, mode_args, cfg.as_deref(), ign.as_deref())? {
        GitleaksResult::Rejected(msg) => {
            report
                .violations
                .push(Violation::new("gitleaks-config", ".gitleaks.toml", msg));
            Ok(GitleaksState::Leaks)
        }
        GitleaksResult::Clean => Ok(GitleaksState::Clean),
        GitleaksResult::Leaks(log) => {
            report.violations.push(Violation::new(
                "gitleaks",
                "",
                format!("gitleaks がシークレットを検出しました（伏字）:\n{log}"),
            ));
            Ok(GitleaksState::Leaks)
        }
    }
}

fn engine_lock_warning(repo: &Path) -> Option<String> {
    let text = std::fs::read_to_string(repo.join(".brain/engine.lock")).ok()?;
    let locked: toml::Value = toml::from_str(&text).ok()?;
    let ver = locked.get("version")?.as_str()?;
    (ver != env!("CARGO_PKG_VERSION")).then(|| {
        format!(
            ".brain/engine.lock のバージョン {ver} と実行中の brain {} が一致しません",
            env!("CARGO_PKG_VERSION")
        )
    })
}

fn finish(mode: &str, report: Report, gl: GitleaksState, commits: usize) -> Output {
    let ok = report.violations.is_empty();
    let mut human = String::new();
    for v in &report.violations {
        let loc = match (&v.commit, v.path.is_empty()) {
            (Some(c), false) => format!("{c}:{}", v.path),
            (Some(c), true) => c.clone(),
            (None, false) => v.path.clone(),
            (None, true) => "-".into(),
        };
        human.push_str(&format!("✗ [{}] {loc}: {}\n", v.rule, v.message));
    }
    if ok {
        human.push_str(&format!("brain check ({mode}): OK\n"));
    } else {
        human.push_str(&format!(
            "brain check ({mode}): {} 件の違反でブロックしました\n",
            report.violations.len()
        ));
    }
    let gl = match gl {
        GitleaksState::Clean => "clean",
        GitleaksState::Leaks => "leaks",
        GitleaksState::Missing => "missing",
    };
    Output::new(
        "check",
        json!({
            "mode": mode,
            "commits_checked": commits,
            "gitleaks": gl,
            "violations": report.violations,
        }),
        human,
    )
    .with_code(if ok { 0 } else { 1 })
    .with_warnings(report.warnings)
}

/// `brain check --staged`：HEAD tree（不在時は空）× ステージ済み index。
pub fn run_staged(repo: &Path) -> AppResult<Output> {
    let mut blobs = CatFile::spawn(repo)?;
    let base = match git::head_commit(repo)? {
        Some(head) => git::tree_of(repo, &head)?,
        None => Tree::new(),
    };
    let cand = git::index_tree(repo)?;
    let mut warnings = Vec::new();
    let policy = policy_from_tree(&base, &mut blobs, &mut warnings)?;
    let mut report = check(&base, &cand, &Ctx::new(&policy), &mut blobs)?;
    report.warnings.splice(0..0, warnings);
    report.warnings.extend(engine_lock_warning(repo));
    let gl = gitleaks_step(
        repo,
        &["--pre-commit".into(), "--staged".into()],
        &base,
        &policy,
        &mut blobs,
        &mut report,
    )?;
    Ok(finish("staged", report, gl, 0))
}

/// `brain check --range <base>..<head>`：範囲内の全新規コミットを親と比較。
pub fn run_range(repo: &Path, range: &str) -> AppResult<Output> {
    let (a, b) = range
        .split_once("..")
        .filter(|(a, b)| !a.is_empty() && !b.is_empty() && !b.starts_with('.'))
        .ok_or_else(|| AppError::config(format!("--range は <base>..<head> 形式: {range}")))?;
    let base_c = git::resolve_commit(repo, a)
        .ok_or_else(|| AppError::config(format!("base コミットを解決できません: {a}")))?;
    let head_c = git::resolve_commit(repo, b)
        .ok_or_else(|| AppError::config(format!("head コミットを解決できません: {b}")))?;
    range_check(repo, Some(&base_c), &head_c)
}

/// 送信予定の全コミット（`base` 不在＝空の宛先なら `head` から到達可能な全履歴）を検査する。
/// `brain sync` が push 前に使う。`base` 側のポリシーを全コミットの保護下限にする。
pub fn run_outgoing(repo: &Path, base: Option<&str>, head: &str) -> AppResult<Output> {
    range_check(repo, base, head)
}

fn range_check(repo: &Path, base_c: Option<&str>, head_c: &str) -> AppResult<Output> {
    let rev_range = match base_c {
        Some(b) => format!("{b}..{head_c}"),
        None => head_c.to_string(),
    };
    let list = git::must(repo, &["rev-list", "--reverse", &rev_range])?;
    let commits: Vec<String> = String::from_utf8_lossy(&list)
        .lines()
        .map(str::to_string)
        .collect();

    let mut blobs = CatFile::spawn(repo)?;
    let mut report = Report::default();
    // 範囲開始時（信頼済み）のポリシーを全コミットの保護下限として適用する。
    let range_base = match base_c {
        Some(b) => git::tree_of(repo, b)?,
        None => Tree::new(),
    };
    let range_policy = policy_from_tree(&range_base, &mut blobs, &mut report.warnings)?;
    let cache = RefCell::new(CheckCache::new());
    let (range_checks, range_bad) =
        checks_from_tree(&range_base, &mut blobs, &mut cache.borrow_mut())?;
    for (p, err) in range_bad {
        report.warnings.push(format!(
            "範囲開始時の {p} が不正です（各コミットで検査）: {err}"
        ));
    }
    for c in &commits {
        let parent = git::first_parent(repo, c)?;
        let base = match &parent {
            Some(p) => git::tree_of(repo, p)?,
            None => Tree::new(),
        };
        let cand = git::tree_of(repo, c)?;
        let policy = policy_from_tree(&base, &mut blobs, &mut report.warnings)?;
        let mut ctx = Ctx::new(&policy);
        ctx.floor.push(&range_policy);
        ctx.floor_checks = range_checks.clone();
        ctx.cache = Some(&cache);
        let r = check(&base, &cand, &ctx, &mut blobs)?;
        let short = c[..c.len().min(10)].to_string();
        report
            .violations
            .extend(r.violations.into_iter().map(|mut v| {
                v.commit = Some(short.clone());
                v
            }));
        report.warnings.extend(r.warnings);
    }
    let gl = gitleaks_step(
        repo,
        &[format!("--log-opts={rev_range}")],
        &range_base,
        &range_policy,
        &mut blobs,
        &mut report,
    )?;
    Ok(finish("range", report, gl, commits.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::MemBlobs;

    struct Fixture {
        blobs: MemBlobs,
        approve: bool,
        floor: Vec<Config>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                blobs: MemBlobs::default(),
                approve: false,
                floor: Vec::new(),
            }
        }
        fn tree_m(&mut self, files: &[(&str, &str, &str)]) -> Tree {
            let mut t = Tree::new();
            for (p, mode, c) in files {
                let oid = crate::vault::sha256_hex(c.as_bytes());
                self.blobs.0.insert(oid.clone(), c.as_bytes().to_vec());
                t.insert(
                    p.to_string(),
                    Entry {
                        mode: mode.to_string(),
                        oid,
                    },
                );
            }
            t
        }
        fn tree(&mut self, files: &[(&str, &str)]) -> Tree {
            let mut t = Tree::new();
            for (p, c) in files {
                let oid = crate::vault::sha256_hex(c.as_bytes());
                self.blobs.0.insert(oid.clone(), c.as_bytes().to_vec());
                t.insert(
                    p.to_string(),
                    Entry {
                        mode: "100644".into(),
                        oid,
                    },
                );
            }
            t
        }
        fn run(&mut self, base: &Tree, cand: &Tree) -> Vec<String> {
            let mut w = Vec::new();
            let policy = policy_from_tree(base, &mut self.blobs, &mut w).unwrap();
            let mut ctx = Ctx::new(&policy);
            ctx.approve_policy_change = self.approve;
            ctx.floor = self.floor.iter().collect();
            check(base, cand, &ctx, &mut self.blobs)
                .unwrap()
                .violations
                .into_iter()
                .map(|v| v.rule.into_owned())
                .collect()
        }
    }

    const ID1: &str = "01JFZ8Q3K7ZM4T2V9XWB6N1C5D";
    const ID2: &str = "01JFZ8Q3K7ZM4T2V9XWB6N1C5E";

    fn md(id: &str, body: &str) -> String {
        format!("---\nid: {id}\n---\n{body}")
    }

    #[test]
    fn clean_add_passes() {
        let mut f = Fixture::new();
        let base = f.tree(&[]);
        let cand = f.tree(&[
            ("30-notes/a.md", &md(ID1, "x")),
            ("30-notes/l0.md", "plain"),
        ]);
        assert!(f.run(&base, &cand).is_empty());
    }

    #[test]
    fn forbidden_paths() {
        let mut f = Fixture::new();
        let base = f.tree(&[]);
        let cand = f.tree(&[
            ("local/private/x.md", "s"),
            ("90-local/y.md", "s"),
            (".brain/index.db", "s"),
            (".claude/settings.local.json", "{}"),
            (".claude/settings.json", "{}"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["forbidden-path"; 4]);
    }

    #[test]
    fn local_rename_union() {
        let mut f = Fixture::new();
        f.approve = true; // local の改名は保護設定の変更（承認済みとして和集合の挙動だけを見る）
        let base = f.tree(&[(CONFIG_PATH, "[folders]\nlocal = \"secret\"\n")]);
        let cand = f.tree(&[
            (CONFIG_PATH, "[folders]\nlocal = \"private2\"\n"),
            ("secret/a.md", "x"),
            ("private2/b.md", "y"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["forbidden-path"; 2]);
    }

    #[test]
    fn source_protection() {
        let mut f = Fixture::new();
        let src = md(ID1, "原文\n");
        let base = f.tree(&[
            ("20-sources/a.md", &src),
            ("20-sources/_files/a.pdf", "PDF"),
        ]);
        // frontmatter（id 以外）の変更は許容
        let ok = f.tree(&[
            (
                "20-sources/a.md",
                &format!("---\nid: {ID1}\ntags: [x]\n---\n原文\n"),
            ),
            ("20-sources/_files/a.pdf", "PDF"),
        ]);
        assert!(f.run(&base, &ok).is_empty());
        let body = f.tree(&[
            ("20-sources/a.md", &md(ID1, "改変\n")),
            ("20-sources/_files/a.pdf", "PDF"),
        ]);
        assert_eq!(f.run(&base, &body), vec!["source-modified"]);
        let id = f.tree(&[
            ("20-sources/a.md", &md(ID2, "原文\n")),
            ("20-sources/_files/a.pdf", "PDF"),
        ]);
        assert_eq!(f.run(&base, &id), vec!["source-modified"]);
        let att = f.tree(&[
            ("20-sources/a.md", &src),
            ("20-sources/_files/a.pdf", "PDF2"),
        ]);
        assert_eq!(f.run(&base, &att), vec!["source-modified"]);
        let del = f.tree(&[("20-sources/a.md", &src)]);
        assert_eq!(f.run(&base, &del), vec!["source-deleted"]);
    }

    #[test]
    fn append_only_areas() {
        let mut f = Fixture::new();
        let ev = "10-journal/events/2026-12/x.md";
        let base = f.tree(&[("00-inbox/a.md", &md(ID1, "a")), (ev, &md(ID2, "e"))]);
        let cand = f.tree(&[("00-inbox/a.md", &md(ID1, "b")), (ev, &md(ID2, "f"))]);
        assert_eq!(f.run(&base, &cand), vec!["append-only-modified"; 2]);
        // inbox の削除（処理済み）は許容、イベントの削除・改名は違反
        let cand = f.tree(&[(ev, &md(ID2, "e"))]);
        assert!(f.run(&base, &cand).is_empty());
        let cand = f.tree(&[("00-inbox/a.md", &md(ID1, "a"))]);
        assert_eq!(f.run(&base, &cand), vec!["append-only-deleted"]);
        let cand = f.tree(&[
            ("00-inbox/a.md", &md(ID1, "a")),
            ("10-journal/events/2026-12/y.md", &md(ID2, "e")),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["append-only-deleted"]);
    }

    #[test]
    fn config_deletion_and_weakening_need_approval() {
        let mut f = Fixture::new();
        let strict = "[secrets]\nmissing = \"block\"\n[guard]\nagents_md_max_bytes = 100\n";
        let base = f.tree(&[(CONFIG_PATH, strict), ("20-sources/a.md", &md(ID1, "x"))]);
        // 削除
        let cand = f.tree(&[("20-sources/a.md", &md(ID1, "x"))]);
        assert_eq!(f.run(&base, &cand), vec!["config-deleted"]);
        // 弱体化（missing=warn、上限拡大、sources 改名）
        for weak in [
            "[secrets]\nmissing = \"warn\"\n[guard]\nagents_md_max_bytes = 100\n",
            "[secrets]\nmissing = \"block\"\n[guard]\nagents_md_max_bytes = 9999\n",
            "[secrets]\nmissing = \"block\"\n[guard]\nagents_md_max_bytes = 100\n[folders]\nsources = \"src2\"\n",
        ] {
            let cand = f.tree(&[(CONFIG_PATH, weak), ("20-sources/a.md", &md(ID1, "x"))]);
            let mut want = vec!["policy-weakened"];
            if weak.contains("src2") {
                want.insert(0, "protected-folder-orphaned"); // 原本を残したままの改名
            }
            assert_eq!(f.run(&base, &cand), want, "{weak}");
            // 承認しても、保護フォルダの残置改名だけは通らない
            f.approve = true;
            let got = f.run(&base, &cand);
            assert_eq!(
                got.contains(&"protected-folder-orphaned".to_string()),
                weak.contains("src2")
            );
            assert!(!got.contains(&"policy-weakened".to_string()));
            f.approve = false;
        }
        // 強化（上限縮小）は承認不要
        let cand = f.tree(&[
            (
                CONFIG_PATH,
                "[secrets]\nmissing = \"block\"\n[guard]\nagents_md_max_bytes = 50\n",
            ),
            ("20-sources/a.md", &md(ID1, "x")),
        ]);
        assert!(f.run(&base, &cand).is_empty());
    }

    #[test]
    fn range_floor_keeps_start_protection_after_config_change() {
        let mut f = Fixture::new();
        f.approve = true;
        let start = Config::parse("").unwrap();
        f.floor.push(start);
        // 承認済みで sources を改名した後でも、範囲開始時の 20-sources/ 保護は維持される
        let moved = "[folders]\nsources = \"src2\"\n";
        let base = f.tree(&[(CONFIG_PATH, moved), ("20-sources/a.md", &md(ID1, "x"))]);
        let cand = f.tree(&[(CONFIG_PATH, moved)]);
        assert_eq!(f.run(&base, &cand), vec!["source-deleted"]);
        f.floor.clear();
        assert!(f.run(&base, &cand).is_empty());
    }

    #[test]
    fn forbidden_is_case_insensitive_and_collisions_rejected() {
        let mut f = Fixture::new();
        let base = f.tree(&[]);
        let cand = f.tree(&[
            ("Local/x.md", "a"),
            (".BRAIN/index.db", "b"),
            (".Claude/Settings.Local.json", "{}"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["forbidden-path"; 3]);
        let cand = f.tree(&[("30-notes/A.md", "a"), ("30-notes/a.md", "b")]);
        assert_eq!(f.run(&base, &cand), vec!["path-collision"; 2]);
        // Unicode 正規化（NFC/NFD）だけが異なるパス（git の precomposeunicode 無しの環境を想定）
        let cand = f.tree(&[
            ("30-notes/\u{304C}.md", "a"),
            ("30-notes/\u{304B}\u{3099}.md", "b"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["path-collision"; 2]);
        // 予約名も NFD/大小違いで迂回できない
        let cand = f.tree(&[("LOCAL/x.md", "a")]);
        assert_eq!(f.run(&base, &cand), vec!["forbidden-path"]);
    }

    #[test]
    fn special_modes_are_rejected_and_not_read() {
        let mut f = Fixture::new();
        let base = f.tree(&[]);
        // gitlink の oid は blob として読めない（MemBlobs に存在しない）
        let mut cand = f.tree_m(&[("30-notes/link.md", "120000", "../local/x")]);
        cand.insert(
            "local/sub".into(),
            Entry {
                mode: "160000".into(),
                oid: "f".repeat(40),
            },
        );
        let mut got = f.run(&base, &cand);
        got.sort();
        assert_eq!(got, vec!["forbidden-path", "special-file", "special-file"]);
        // base の設定が symlink なら既定ポリシー＋警告
        let b = f.tree_m(&[(CONFIG_PATH, "120000", "x")]);
        let mut w = Vec::new();
        assert_eq!(
            policy_from_tree(&b, &mut f.blobs, &mut w).unwrap(),
            Config::default()
        );
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn broken_yaml_and_duplicates() {
        let mut f = Fixture::new();
        let base = f.tree(&[("30-notes/a.md", &md(ID1, "a"))]);
        let cand = f.tree(&[
            ("30-notes/a.md", &md(ID1, "a")),
            ("30-notes/b.md", &md(ID1, "b")),
            ("30-notes/c.md", "---\nid: [broken\n---\n"),
        ]);
        let mut got = f.run(&base, &cand);
        got.sort();
        assert_eq!(got, vec!["broken-frontmatter", "duplicate-id"]);
    }

    #[test]
    fn agents_budget_uses_base_policy() {
        let mut f = Fixture::new();
        let base = f.tree(&[(CONFIG_PATH, "[guard]\nagents_md_max_bytes = 10\n")]);
        let big = "x".repeat(20);
        let cand = f.tree(&[
            (CONFIG_PATH, "[guard]\nagents_md_max_bytes = 100000\n"),
            ("AGENTS.md", &big),
        ]);
        // 上限の拡大は保護設定の弱体化（承認なしでは違反）だが、予算判定自体は base 側を使う
        assert_eq!(
            f.run(&base, &cand),
            vec!["policy-weakened", "agents-md-budget"]
        );
        // 初回（空 base）は内蔵既定 4096B
        let empty = f.tree(&[]);
        let huge = "y".repeat(5000);
        let cand = f.tree(&[("AGENTS.md", &huge)]);
        assert_eq!(f.run(&empty, &cand), vec!["agents-md-budget"]);
    }

    #[test]
    fn invalid_candidate_config_blocks() {
        let mut f = Fixture::new();
        let base = f.tree(&[]);
        let cand = f.tree(&[(CONFIG_PATH, "[folders]\nlocal = \"../x\"\n")]);
        assert_eq!(f.run(&base, &cand), vec!["config-invalid"]);
    }

    const CHK: &str = "_brain/checks/no-todo.toml";
    const CHK_TOML: &str =
        "id = \"no-todo\"\ndescription = \"TODO 禁止\"\nforbid_regex = \"TODO\"\n";

    #[test]
    fn custom_checks_from_base_apply_to_changed_notes() {
        let mut f = Fixture::new();
        let base = f.tree(&[(CHK, CHK_TOML), ("30-notes/old.md", "TODO 既存")]);
        // 変更ファイルのみ対象（既存の違反は巻き込まない）
        let cand = f.tree(&[
            (CHK, CHK_TOML),
            ("30-notes/old.md", "TODO 既存"),
            ("30-notes/new.md", "TODO 新規"),
            ("00-inbox/x.md", "TODO 範囲外"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["custom-check:no-todo"]);
        // 初回コミット（空 base）は candidate 側の定義を使う
        let empty = f.tree(&[]);
        let cand = f.tree(&[(CHK, CHK_TOML), ("30-notes/a.md", "TODO")]);
        assert_eq!(f.run(&empty, &cand), vec!["custom-check:no-todo"]);
        // 非初回で同時に追加された定義はまだ適用しない
        let base = f.tree(&[("30-notes/z.md", "z")]);
        let cand = f.tree(&[
            ("30-notes/z.md", "z"),
            (CHK, CHK_TOML),
            ("30-notes/a.md", "TODO"),
        ]);
        assert!(f.run(&base, &cand).is_empty());
    }

    #[test]
    fn custom_checks_without_scope_cover_every_notes_folder() {
        let mut f = Fixture::new();
        let cfg = "[folders]\nnotes = [\"30-knowledge\", \"40-projects\"]\n";
        let base = f.tree(&[(CONFIG_PATH, cfg), (CHK, CHK_TOML)]);
        let cand = f.tree(&[
            (CONFIG_PATH, cfg),
            (CHK, CHK_TOML),
            ("40-projects/a/b.md", "TODO 案件"),
            ("30-notes/x.md", "TODO 対象外"),
        ]);
        let r = f.run(&base, &cand);
        assert_eq!(r, vec!["custom-check:no-todo"]);
        // 初回コミットでは候補側の notes 設定も対象に含める
        let empty = f.tree(&[]);
        let cand = f.tree(&[
            (CONFIG_PATH, cfg),
            (CHK, CHK_TOML),
            ("30-knowledge/a.md", "TODO"),
        ]);
        assert_eq!(f.run(&empty, &cand), vec!["custom-check:no-todo"]);
        // 既存エントリのある notes 要素の削除は保護設定の緩和（承認が必要）。
        // 空の要素の削除・追加・並べ替えは緩和ではない
        let one = "[folders]\nnotes = \"30-knowledge\"\n";
        let cand = f.tree(&[(CONFIG_PATH, one), (CHK, CHK_TOML)]);
        assert!(f.run(&base, &cand).is_empty());
        let filled = f.tree(&[
            (CONFIG_PATH, cfg),
            (CHK, CHK_TOML),
            ("40-projects/p.md", "p"),
        ]);
        let cand = f.tree(&[
            (CONFIG_PATH, one),
            (CHK, CHK_TOML),
            ("40-projects/p.md", "p"),
        ]);
        assert_eq!(f.run(&filled, &cand), vec!["policy-weakened"]);
        let more = "[folders]\nnotes = [\"40-projects\", \"30-knowledge\", \"50-x\"]\n";
        let cand = f.tree(&[
            (CONFIG_PATH, more),
            (CHK, CHK_TOML),
            ("40-projects/p.md", "p"),
        ]);
        assert!(f.run(&filled, &cand).is_empty());
    }

    #[test]
    fn custom_checks_cover_notes_folders_added_by_the_candidate() {
        let mut f = Fixture::new();
        let cfg = "[folders]\nnotes = \"30-knowledge\"\n";
        let base = f.tree(&[
            (CONFIG_PATH, cfg),
            (CHK, CHK_TOML),
            ("30-knowledge/a.md", "a"),
        ]);
        // 旧要素を残したまま新要素を追加し、同じコミットで違反ノートを置く
        let added = "[folders]\nnotes = [\"30-knowledge\", \"40-projects\"]\n";
        let cand = f.tree(&[
            (CONFIG_PATH, added),
            (CHK, CHK_TOML),
            ("30-knowledge/a.md", "a"),
            ("40-projects/p.md", "TODO"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["custom-check:no-todo"]);
    }

    #[test]
    fn custom_check_definitions_need_approval_to_weaken() {
        let mut f = Fixture::new();
        let base = f.tree(&[(CHK, CHK_TOML)]);
        let del = f.tree(&[("30-notes/a.md", "a")]);
        assert_eq!(f.run(&base, &del), vec!["check-deleted"]);
        let loose = CHK_TOML.replace("TODO\"", "NEVERMATCH\"");
        let cand = f.tree(&[(CHK, &loose)]);
        assert_eq!(f.run(&base, &cand), vec!["check-weakened"]);
        let invalid = f.tree(&[(CHK, "id = \"no-todo\"\nbogus = 1\n")]);
        assert_eq!(f.run(&base, &invalid), vec!["check-invalid"]);
        let misplaced = f.tree(&[(CHK, CHK_TOML), ("_brain/checks/readme.md", "x")]);
        assert_eq!(f.run(&base, &misplaced), vec!["check-invalid"]);
        // 説明変更・必須キー追加（厳格化）は承認不要
        let stricter = format!(
            "{}require_frontmatter = [\"id\"]\n",
            CHK_TOML.replace("TODO 禁止", "改")
        );
        let cand = f.tree(&[(CHK, &stricter)]);
        assert!(f.run(&base, &cand).is_empty());
        f.approve = true;
        assert!(f.run(&base, &del).is_empty());
        let cand = f.tree(&[(CHK, &loose)]);
        assert!(f.run(&base, &cand).is_empty());
        // 承認しても不正な定義は通らない
        assert_eq!(f.run(&base, &invalid), vec!["check-invalid"]);
    }

    #[test]
    fn custom_checks_reject_variant_paths_and_keep_invalid_trusted_defs_blocking() {
        let mut f = Fixture::new();
        let base = f.tree(&[("30-notes/z.md", "z")]);
        // 予約領域の大小文字違い（case-insensitive FS では同じ場所）は拒否
        let cand = f.tree(&[
            ("30-notes/z.md", "z"),
            ("_Brain/Checks/no-todo.toml", CHK_TOML),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["check-invalid"]);
        // base の壊れた定義：無関係な変更でもブロック、修復は通す
        let broken = "id = \"no-todo\"\ndescription = \"x\"\nforbid_regex = \"(\"\n";
        let base = f.tree(&[(CHK, broken)]);
        let cand = f.tree(&[(CHK, broken), ("30-notes/a.md", "a")]);
        assert_eq!(f.run(&base, &cand), vec!["check-invalid"]);
        let cand = f.tree(&[(CHK, CHK_TOML), ("30-notes/a.md", "a")]);
        assert!(f.run(&base, &cand).is_empty());
        // UTF-8 不正な定義は lossy 変換せず不正扱い
        let mut cand = f.tree(&[]);
        let oid = "bad-utf8".to_string();
        f.blobs
            .0
            .insert(oid.clone(), b"id = \"no-todo\"\xff".to_vec());
        cand.insert(
            CHK.into(),
            Entry {
                mode: "100644".into(),
                oid,
            },
        );
        let empty = f.tree(&[]);
        assert_eq!(f.run(&empty, &cand), vec!["check-invalid"]);
    }

    #[test]
    fn custom_checks_use_base_for_frozen_and_type_and_fold_scope() {
        let mut f = Fixture::new();
        let def = "id = \"no-todo\"\ndescription = \"d\"\nnote_type = \"decision\"\nforbid_regex = \"TODO\"\n";
        let active = "---\ntype: decision\n---\n本文\n";
        let base = f.tree(&[(CHK, def), ("30-notes/a.md", active)]);
        // 凍結の自己申告と同時の本文変更・型の消去は回避にならない
        for cand_note in [
            "---\ntype: decision\nstatus: superseded\n---\nTODO\n",
            "---\ntype: note\n---\nTODO\n",
        ] {
            let cand = f.tree(&[(CHK, def), ("30-notes/a.md", cand_note)]);
            assert_eq!(
                f.run(&base, &cand),
                vec!["custom-check:no-todo"],
                "{cand_note}"
            );
        }
        // 正規の凍結（supersede / retract / 卒業：本文不変で frontmatter だけ変わる）は通す
        let old_todo = "---\ntype: decision\n---\nTODO 既存\n";
        let base2 = f.tree(&[(CHK, def), ("30-notes/old.md", old_todo)]);
        let cand = f.tree(&[
            (CHK, def),
            (
                "30-notes/old.md",
                "---\ntype: decision\nstatus: superseded\n---\nTODO 既存\n",
            ),
        ]);
        assert!(f.run(&base2, &cand).is_empty());
        // 大小文字違いのディレクトリ・拡張子も同じ論理パスとして評価
        let cand = f.tree(&[
            (CHK, def),
            ("30-notes/a.md", active),
            ("30-NOTES/b.MD", "---\ntype: decision\n---\nTODO\n"),
        ]);
        assert_eq!(f.run(&base, &cand), vec!["custom-check:no-todo"]);
    }

    #[test]
    fn check_cache_compiles_each_definition_once() {
        let mut f = Fixture::new();
        let base = f.tree(&[(CHK, CHK_TOML)]);
        let cand = f.tree(&[(CHK, CHK_TOML), ("30-notes/a.md", "TODO")]);
        let cache = RefCell::new(CheckCache::new());
        let mut w = Vec::new();
        let policy = policy_from_tree(&base, &mut f.blobs, &mut w).unwrap();
        for _ in 0..3 {
            let mut ctx = Ctx::new(&policy);
            ctx.cache = Some(&cache);
            let r = check(&base, &cand, &ctx, &mut f.blobs).unwrap();
            assert_eq!(r.violations.len(), 1);
        }
        assert_eq!(cache.borrow().len(), 1);
    }

    #[test]
    fn body_bytes_after_fence() {
        assert_eq!(body_bytes(b"---\na: 1\n---\nbody"), b"body");
        assert_eq!(body_bytes(b"plain"), b"plain");
    }
}
