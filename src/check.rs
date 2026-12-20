//! `brain check`：純粋関数ゲート `check(base_tree, candidate_tree, policy_at_base)`。
//!
//! 現在時刻・ネットワーク・DB・未ステージ作業ツリーに依存しない。ポリシーと gitleaks
//! 設定は常に base（`HEAD`）側から読む。

use crate::config::MissingPolicy;
use crate::config::{CONFIG_PATH, Config};
use crate::error::{AppError, AppResult};
use crate::frontmatter::{Parsed, Split, parse, split};
use crate::git::{self, BlobSource, CatFile};
use crate::output::Output;
use crate::secrets::{self, GitleaksResult};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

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

pub type Tree = BTreeMap<String, Entry>;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Violation {
    pub rule: &'static str,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl Violation {
    fn new(rule: &'static str, path: &str, message: impl Into<String>) -> Self {
        Self {
            rule,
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

fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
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
            path == f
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

/// 純粋関数ゲート。
pub fn check(
    base: &Tree,
    cand: &Tree,
    policy: &Config,
    blobs: &mut dyn BlobSource,
) -> AppResult<Report> {
    let mut report = Report::default();
    let v = &mut report.violations;

    let changed: Vec<&String> = cand
        .iter()
        .filter(|(p, e)| base.get(*p) != Some(*e))
        .map(|(p, _)| p)
        .collect();

    // 候補側の設定（変更時のみ）：和集合計算と妥当性。
    let mut cand_policy: Option<Config> = None;
    if let Some(e) = cand.get(CONFIG_PATH)
        && base.get(CONFIG_PATH) != Some(e)
    {
        let data = blobs.read(&e.oid)?;
        match Config::parse(&String::from_utf8_lossy(&data)) {
            Ok(c) => cand_policy = Some(c),
            Err(err) => v.push(Violation::new("config-invalid", CONFIG_PATH, err.message)),
        }
    }
    let mut policies = vec![policy];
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

    // 2. 内蔵シークレットスキャン（変更 blob）
    for p in &changed {
        let data = blobs.read(&cand[*p].oid)?;
        for f in secrets::scan(&data) {
            v.push(Violation::new(
                "secret",
                p,
                format!("{} を検出（{} 行目、値は伏字）", f.rule, f.line),
            ));
        }
    }

    // 3. 原本・追記専用領域の保護（base 側ポリシーのフォルダで判定）
    let folders = &policy.folders;
    let events = folders.events();
    for (p, be) in base {
        let ce = cand.get(p);
        if under(p, &folders.sources) {
            let Some(ce) = ce else {
                v.push(Violation::new(
                    "source-deleted",
                    p,
                    "sources/ の原本は削除できません",
                ));
                continue;
            };
            if ce.mode != be.mode {
                v.push(Violation::new(
                    "source-modified",
                    p,
                    "sources/ 原本のモード変更は禁止です",
                ));
            }
            if ce.oid == be.oid {
                continue;
            }
            if p.ends_with(".md") {
                let old = blobs.read(&be.oid)?;
                let new = blobs.read(&ce.oid)?;
                if frontmatter_id(&old) != frontmatter_id(&new) {
                    v.push(Violation::new(
                        "source-modified",
                        p,
                        "sources/ 原本の id は変更できません",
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
                            "sources/ 原本の本文は改変できません（sha256 {}… → {}…）",
                            &ho[..12],
                            &hn[..12]
                        ),
                    ));
                }
            } else {
                v.push(Violation::new(
                    "source-modified",
                    p,
                    "sources/ の添付は改変できません",
                ));
            }
        } else if (under(p, &folders.inbox) || under(p, &events))
            && let Some(ce) = ce
            && ce != be
        {
            v.push(Violation::new(
                "append-only-modified",
                p,
                "inbox/ と journal/events/ は Create-only です（既存ファイルの改変は禁止）",
            ));
        }
    }

    // 4a. 構文破壊（変更された .md）
    for p in changed.iter().filter(|p| p.ends_with(".md")) {
        let data = blobs.read(&cand[*p].oid)?;
        if let Parsed::Broken(reason) = parse(&data) {
            v.push(Violation::new("broken-frontmatter", p, reason));
        }
    }

    // 4b. 候補 tree 全体での重複 ID
    let changed_set: BTreeSet<&String> = changed.iter().copied().collect();
    let mut ids: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for (p, e) in cand.iter().filter(|(p, _)| p.ends_with(".md")) {
        if is_forbidden(p, &forbidden) {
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

    Ok(report)
}

fn blob_of(tree: &Tree, path: &str, blobs: &mut dyn BlobSource) -> AppResult<Option<Vec<u8>>> {
    match tree.get(path) {
        Some(e) => Ok(Some(blobs.read(&e.oid)?)),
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
    let cfg = blob_of(base, ".gitleaks.toml", blobs)?;
    let ign = blob_of(base, ".gitleaksignore", blobs)?;
    match secrets::run_gitleaks(&bin, repo, mode_args, cfg.as_deref(), ign.as_deref())? {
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
    let base = match git::resolve_commit(repo, "HEAD") {
        Some(head) => git::tree_of(repo, &head)?,
        None => Tree::new(),
    };
    let cand = git::index_tree(repo)?;
    let mut warnings = Vec::new();
    let policy = policy_from_tree(&base, &mut blobs, &mut warnings)?;
    let mut report = check(&base, &cand, &policy, &mut blobs)?;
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
    let list = git::must(
        repo,
        &["rev-list", "--reverse", &format!("{base_c}..{head_c}")],
    )?;
    let commits: Vec<String> = String::from_utf8_lossy(&list)
        .lines()
        .map(str::to_string)
        .collect();

    let mut blobs = CatFile::spawn(repo)?;
    let mut report = Report::default();
    for c in &commits {
        let parent = git::resolve_commit(repo, &format!("{c}^1"));
        let base = match &parent {
            Some(p) => git::tree_of(repo, p)?,
            None => Tree::new(),
        };
        let cand = git::tree_of(repo, c)?;
        let policy = policy_from_tree(&base, &mut blobs, &mut report.warnings)?;
        let r = check(&base, &cand, &policy, &mut blobs)?;
        let short = c[..c.len().min(10)].to_string();
        report
            .violations
            .extend(r.violations.into_iter().map(|mut v| {
                v.commit = Some(short.clone());
                v
            }));
        report.warnings.extend(r.warnings);
    }
    let range_base = git::tree_of(repo, &base_c)?;
    let range_policy = policy_from_tree(&range_base, &mut blobs, &mut report.warnings)?;
    let gl = gitleaks_step(
        repo,
        &[format!("--log-opts={base_c}..{head_c}")],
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
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                blobs: MemBlobs::default(),
            }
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
        fn run(&mut self, base: &Tree, cand: &Tree) -> Vec<&'static str> {
            let mut w = Vec::new();
            let policy = policy_from_tree(base, &mut self.blobs, &mut w).unwrap();
            check(base, cand, &policy, &mut self.blobs)
                .unwrap()
                .violations
                .into_iter()
                .map(|v| v.rule)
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
        let cand = f.tree(&[("notes/a.md", &md(ID1, "x")), ("notes/l0.md", "plain")]);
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
        let base = f.tree(&[("sources/a.md", &src), ("sources/_files/a.pdf", "PDF")]);
        // frontmatter（id 以外）の変更は許容
        let ok = f.tree(&[
            (
                "sources/a.md",
                &format!("---\nid: {ID1}\ntags: [x]\n---\n原文\n"),
            ),
            ("sources/_files/a.pdf", "PDF"),
        ]);
        assert!(f.run(&base, &ok).is_empty());
        let body = f.tree(&[
            ("sources/a.md", &md(ID1, "改変\n")),
            ("sources/_files/a.pdf", "PDF"),
        ]);
        assert_eq!(f.run(&base, &body), vec!["source-modified"]);
        let id = f.tree(&[
            ("sources/a.md", &md(ID2, "原文\n")),
            ("sources/_files/a.pdf", "PDF"),
        ]);
        assert_eq!(f.run(&base, &id), vec!["source-modified"]);
        let att = f.tree(&[("sources/a.md", &src), ("sources/_files/a.pdf", "PDF2")]);
        assert_eq!(f.run(&base, &att), vec!["source-modified"]);
        let del = f.tree(&[("sources/a.md", &src)]);
        assert_eq!(f.run(&base, &del), vec!["source-deleted"]);
    }

    #[test]
    fn append_only_areas() {
        let mut f = Fixture::new();
        let ev = "journal/events/2026-12/x.md";
        let base = f.tree(&[("inbox/a.md", &md(ID1, "a")), (ev, &md(ID2, "e"))]);
        let cand = f.tree(&[("inbox/a.md", &md(ID1, "b")), (ev, &md(ID2, "f"))]);
        assert_eq!(f.run(&base, &cand), vec!["append-only-modified"; 2]);
        // 削除（処理済み）は許容
        let cand = f.tree(&[]);
        assert!(f.run(&base, &cand).is_empty());
    }

    #[test]
    fn broken_yaml_and_duplicates() {
        let mut f = Fixture::new();
        let base = f.tree(&[("notes/a.md", &md(ID1, "a"))]);
        let cand = f.tree(&[
            ("notes/a.md", &md(ID1, "a")),
            ("notes/b.md", &md(ID1, "b")),
            ("notes/c.md", "---\nid: [broken\n---\n"),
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
        assert_eq!(f.run(&base, &cand), vec!["agents-md-budget"]);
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

    #[test]
    fn body_bytes_after_fence() {
        assert_eq!(body_bytes(b"---\na: 1\n---\nbody"), b"body");
        assert_eq!(body_bytes(b"plain"), b"plain");
    }
}
