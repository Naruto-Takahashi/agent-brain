//! SQLite 索引（`brain reindex [--full]`）。
//!
//! - 格納先：`$XDG_CACHE_HOME/agent-brain/<vault-hash>/index.db`（不可時は `.brain/index.db`）。
//!   `sources/` は同型の別 DB（`sources.db`）に分離する。
//! - FTS5 は contentless（`content=''`, `contentless_delete=1`）。部分 UPDATE はせず DELETE+INSERT で統一。
//! - 単独 writer（`flock`）、`mtime + size` Fast Path → 不一致のみ `sha256`。

use crate::chunk;
use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, Parsed};
use crate::oplog;
use crate::output::Output;
use crate::textnorm::{fold, index_text};
use crate::vault::{FileLock, Role, Vault, Verified, sha256_hex};
use rusqlite::{Connection, OpenFlags, Transaction, params};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

/// 索引スキーマ版（不一致なら全再構築）。
pub const SCHEMA_VERSION: i64 = 2;
/// 1 ファイルのサイズ上限（暴走防止）。
pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// 1 回の増分処理で更新するファイル数の上限（停止条件）。
pub const MAX_CHANGES_PER_RUN: usize = 20_000;
/// 増分更新後に `optimize` を実行する変更件数の閾値。
const OPTIMIZE_THRESHOLD: usize = 500;

pub const MAIN_DB: &str = "index.db";
pub const SOURCES_DB: &str = "sources.db";

/// FTS5 定義。トークナイザは `unicode61 remove_diacritics 0 tokenchars "_"` と等価
/// （SQLite の tokenize 引数解析上、外側を二重引用・内側を単引用で記述する）。
const SCHEMA_SQL: &str = r#"
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE files(
    path TEXT PRIMARY KEY,
    mtime_ns INTEGER NOT NULL,
    size INTEGER NOT NULL,
    sha256 TEXT NOT NULL,
    indexed INTEGER NOT NULL
);
CREATE TABLE notes(
    path TEXT PRIMARY KEY,
    uid TEXT,
    title TEXT NOT NULL,
    role TEXT NOT NULL,
    level TEXT NOT NULL,
    type TEXT,
    status TEXT,
    effective TEXT,
    until TEXT,
    superseded_by TEXT,
    graduated_to TEXT,
    fresh TEXT,
    rev TEXT NOT NULL
);
CREATE TABLE chunks(
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL,
    sec INTEGER NOT NULL,
    heading TEXT NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX chunks_path ON chunks(path);
CREATE TABLE names(path TEXT NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL);
CREATE INDEX names_name ON names(name);
CREATE INDEX names_path ON names(path);
CREATE TABLE links(src TEXT NOT NULL, target TEXT NOT NULL);
CREATE TABLE signals(path TEXT NOT NULL, key TEXT NOT NULL);
CREATE INDEX signals_path ON signals(path);
CREATE INDEX links_src ON links(src);
CREATE INDEX links_target ON links(target);
CREATE VIRTUAL TABLE fts USING fts5(
    meta, heading, body,
    content='', contentless_delete=1,
    tokenize="unicode61 remove_diacritics 0 tokenchars '_'"
);
"#;

/// 索引 DB の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Db {
    Main,
    Sources,
}

impl Db {
    pub fn file(self) -> &'static str {
        match self {
            Db::Main => MAIN_DB,
            Db::Sources => SOURCES_DB,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Db::Main => "notes",
            Db::Sources => "sources",
        }
    }
    /// その役割のファイルをこの DB が担当するか。
    pub fn holds(self, role: Role) -> bool {
        match self {
            Db::Main => matches!(
                role,
                Role::Notes | Role::Inbox | Role::Events | Role::Journal
            ),
            Db::Sources => role == Role::Sources,
        }
    }
}

// ---------------------------------------------------------------- 格納先

/// Vault ごとのキャッシュディレクトリ候補（`$XDG_CACHE_HOME` → `$HOME/.cache`）。
fn xdg_dir(vault: &Vault) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache"))
        })?;
    let hash = sha256_hex(vault.root.to_string_lossy().as_bytes());
    Some(base.join("agent-brain").join(&hash[..16]))
}

fn fallback_dir(vault: &Vault) -> PathBuf {
    vault.state_dir()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

fn prepare_dir(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    set_mode(dir, 0o700);
    // 書込可否を実際に確かめる
    let probe = dir.join(format!(".probe-{}", ulid::Ulid::new()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 書込用ディレクトリ（XDG 優先、不可なら `.brain/`）。
pub fn write_dir(vault: &Vault) -> AppResult<PathBuf> {
    if let Some(d) = xdg_dir(vault)
        && prepare_dir(&d)
    {
        return Ok(d);
    }
    let d = fallback_dir(vault);
    if prepare_dir(&d) {
        return Ok(d);
    }
    Err(AppError::runtime(format!(
        "索引の格納先を作成できません: {}",
        d.display()
    )))
}

/// 読取用 DB パス（XDG → `.brain/` の順で既存のものを探す）。
pub fn read_path(vault: &Vault, db: Db) -> Option<PathBuf> {
    xdg_dir(vault)
        .map(|d| d.join(db.file()))
        .into_iter()
        .chain(std::iter::once(fallback_dir(vault).join(db.file())))
        .find(|p| p.is_file())
}

/// 読取専用で開く（書き込みをしない）。
pub fn open_ro(path: &Path) -> AppResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(db_err)?;
    conn.execute_batch("PRAGMA query_only = 1;")
        .map_err(db_err)?;
    let ver: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .ok();
    if ver.as_deref() != Some(&SCHEMA_VERSION.to_string()) {
        return Err(AppError::config(
            "索引のスキーマ版が一致しません。`brain reindex --full` を実行してください",
        ));
    }
    Ok(conn)
}

pub fn db_err(e: rusqlite::Error) -> AppError {
    AppError::runtime(format!("SQLite エラー: {e}"))
}

fn open_rw(path: &Path) -> AppResult<Connection> {
    if !path.exists() {
        let mut o = OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        o.open(path)?;
    }
    set_mode(path, 0o600);
    let conn = Connection::open(path).map_err(db_err)?;
    // `--full` の原子的置換と整合させるため WAL は使わない
    conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA synchronous = FULL;")
        .map_err(db_err)?;
    Ok(conn)
}

fn create_schema(conn: &Connection) -> AppResult<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(db_err)?;
    conn.execute(
        "INSERT INTO meta(key, value) VALUES ('schema_version', ?1)",
        [SCHEMA_VERSION.to_string()],
    )
    .map_err(db_err)?;
    Ok(())
}

fn schema_ok(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT value FROM meta WHERE key = 'schema_version'",
        [],
        |r| r.get::<_, String>(0),
    )
    .ok()
        == Some(SCHEMA_VERSION.to_string())
}

// ---------------------------------------------------------------- 走査

struct DiskFile {
    rel: String,
    mtime_ns: i64,
    size: u64,
}

fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i64)
}

/// 索引対象ファイル（シンボリックリンクは辿らない、禁止領域・ドット・`_brain/` は除外）。
/// 走査できなかった項目は `failed` に記録する（黙殺しない）。
fn scan(vault: &Vault, db: Db, failed: &mut Vec<String>) -> Vec<DiskFile> {
    let mut out = Vec::new();
    let walker = walkdir::WalkDir::new(&vault.root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let rel = vault.rel(e.path());
            !matches!(vault.role_of(&rel), Role::Forbidden)
        });
    for e in walker {
        let e = match e {
            Ok(e) => e,
            Err(err) => {
                let p = err.path().map(|p| vault.rel(p)).unwrap_or_default();
                if db.holds(vault.role_of(&p)) || p.is_empty() {
                    failed.push(format!("{p}: 走査できません: {err}"));
                }
                continue;
            }
        };
        if !e.file_type().is_file() || e.path().extension().is_none_or(|x| x != "md") {
            continue;
        }
        let rel = vault.rel(e.path());
        let role = vault.role_of(&rel);
        if !db.holds(role) {
            continue;
        }
        let meta = match e.metadata() {
            Ok(m) => m,
            Err(err) => {
                failed.push(format!("{rel}: 属性を読めません: {err}"));
                continue;
            }
        };
        out.push(DiskFile {
            rel,
            mtime_ns: mtime_ns(&meta),
            size: meta.len(),
        });
    }
    out
}

// ---------------------------------------------------------------- 1 ファイルの索引

/// frontmatter 値の日付部分（`YYYY-MM-DD`）。
fn date_part(s: Option<String>) -> Option<String> {
    s.map(|v| v.chars().take(10).collect::<String>())
        .filter(|v| v.len() == 10)
}

/// `[[target]]` から対象名を取り出す。
pub fn link_target(s: &str) -> Option<String> {
    let caps = crate::lint::link_re().captures(s)?;
    let t = caps.get(1)?.as_str().trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// リンク・名前の照合キー（NFKC ＋小文字、`.md` 除去、末尾セグメントではなく全体）。
pub fn name_key(s: &str) -> String {
    let f = fold(s.trim());
    f.strip_suffix(".md").map(str::to_string).unwrap_or(f)
}

fn remove_path(tx: &Transaction, path: &str) -> AppResult<()> {
    tx.execute(
        "DELETE FROM fts WHERE rowid IN (SELECT id FROM chunks WHERE path = ?1)",
        [path],
    )
    .map_err(db_err)?;
    for sql in [
        "DELETE FROM chunks WHERE path = ?1",
        "DELETE FROM names WHERE path = ?1",
        "DELETE FROM links WHERE src = ?1",
        "DELETE FROM signals WHERE path = ?1",
        "DELETE FROM notes WHERE path = ?1",
    ] {
        tx.execute(sql, [path]).map_err(db_err)?;
    }
    Ok(())
}

/// 1 ファイルを索引へ投入し、投入したチャンク数を返す。
fn index_file(tx: &Transaction, f: &Verified) -> AppResult<usize> {
    let (data, sha) = (f.data.as_slice(), f.rev.as_str());
    let title = Path::new(&f.rel)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (fm, body, level) = match frontmatter::parse(data) {
        Parsed::Plain { body } => (None, body, "L0"),
        Parsed::Ok { fm, body } => {
            let lvl = if fm.get_str("type").is_some() {
                "L2"
            } else {
                "L1"
            };
            (Some(fm), body, lvl)
        }
        Parsed::Broken(_) => (None, data, "broken"),
    };
    let body = String::from_utf8_lossy(body).into_owned();
    let get = |k: &str| fm.as_ref().and_then(|m| m.get_str(k));
    let list = |k: &str| fm.as_ref().map(|m| m.get_list(k)).unwrap_or_default();
    let aliases = list("aliases");
    let tags: Vec<String> = list("tags")
        .into_iter()
        .map(|t| t.trim_start_matches('#').to_string())
        .collect();
    let fresh = date_part(get("verified_at"))
        .or_else(|| date_part(get("updated")))
        .or_else(|| date_part(get("created")));
    tx.execute(
        "INSERT INTO notes(path, uid, title, role, level, type, status, effective, until, superseded_by, graduated_to, fresh, rev)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            f.rel,
            get("id"),
            title,
            f.role.label(),
            level,
            get("type"),
            get("status"),
            date_part(get("effective")),
            date_part(get("until")),
            get("superseded_by").and_then(|s| link_target(&s).or(Some(s))),
            get("graduated_to"),
            fresh,
            sha,
        ],
    )
    .map_err(db_err)?;

    // 反復シグナル（brief が本文を読まずに集計する。notes/ と journal/events/ のみ）
    if matches!(f.role, Role::Notes | Role::Events)
        && let Some(m) = &fm
    {
        for k in crate::reflect::signal_keys(m) {
            tx.execute(
                "INSERT INTO signals(path, key) VALUES (?1, ?2)",
                params![f.rel, k],
            )
            .map_err(db_err)?;
        }
    }

    // 名前（タイトル・別名・パス）とタグ
    let mut names: Vec<(String, &str)> = vec![(name_key(&title), "title")];
    names.extend(aliases.iter().map(|a| (name_key(a), "alias")));
    names.push((name_key(&f.rel), "path"));
    names.extend(tags.iter().map(|t| (name_key(t), "tag")));
    let mut seen = HashSet::new();
    for (n, kind) in names {
        if !n.is_empty() && seen.insert((n.clone(), kind)) {
            tx.execute(
                "INSERT INTO names(path, name, kind) VALUES (?1, ?2, ?3)",
                params![f.rel, n, kind],
            )
            .map_err(db_err)?;
        }
    }

    // リンク（本文のコード外 ＋ frontmatter の参照系キー）
    let mut targets: HashSet<String> = HashSet::new();
    let stripped = crate::lint::strip_code(&body);
    for c in crate::lint::link_re().captures_iter(&stripped) {
        if let Some(t) = c
            .get(1)
            .map(|m| m.as_str().trim())
            .filter(|t| !t.is_empty())
        {
            targets.insert(name_key(t));
        }
    }
    for k in ["supersedes", "superseded_by", "project", "sources"] {
        for v in list(k) {
            if let Some(t) = link_target(&v) {
                targets.insert(name_key(&t));
            }
        }
    }
    let mut targets: Vec<String> = targets.into_iter().collect();
    targets.sort();
    for t in targets {
        tx.execute(
            "INSERT INTO links(src, target) VALUES (?1, ?2)",
            params![f.rel, t],
        )
        .map_err(db_err)?;
    }

    // チャンク：sec_0 はメタ専用行（title / aliases / tags）
    let mut meta_lines = vec![title.clone()];
    meta_lines.extend(aliases.iter().cloned());
    meta_lines.extend(tags.iter().cloned());
    let meta_text = meta_lines.join("\n");
    let mut n = 0usize;
    let mut insert = |sec: i64, heading: &str, text: &str, meta: &str| -> AppResult<()> {
        tx.execute(
            "INSERT INTO chunks(path, sec, heading, text) VALUES (?1, ?2, ?3, ?4)",
            params![f.rel, sec, heading, text],
        )
        .map_err(db_err)?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO fts(rowid, meta, heading, body) VALUES (?1, ?2, ?3, ?4)",
            params![
                id,
                index_text(meta),
                index_text(heading),
                // sec_0 はメタ専用行：本文列には入れない（長文ノートの重複ブースト防止）
                if sec == 0 {
                    String::new()
                } else {
                    index_text(text)
                }
            ],
        )
        .map_err(db_err)?;
        n += 1;
        Ok(())
    };
    insert(0, "", &meta_text, &meta_text)?;
    let mut sec = 1i64;
    for s in chunk::sections(&body) {
        let content = &body[s.content_start..s.end];
        let pieces = chunk::split_long(content, chunk::SECTION_MAX_CHARS);
        if pieces.iter().all(|p| p.trim().is_empty()) {
            if !s.heading.is_empty() {
                insert(sec, &s.heading, "", "")?;
                sec += 1;
            }
            continue;
        }
        for p in pieces {
            insert(sec, &s.heading, p, "")?;
            sec += 1;
        }
    }
    Ok(n)
}

// ---------------------------------------------------------------- 実行

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Stats {
    pub scanned: usize,
    pub changed: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub skipped_large: Vec<String>,
    /// 走査・読取・役割照合に失敗した項目（索引から外し、未完了扱い）。
    pub failed: Vec<String>,
    pub chunks: i64,
    pub incomplete: bool,
}

fn upsert_file(
    tx: &Transaction,
    rel: &str,
    mtime_ns: i64,
    size: u64,
    sha: &str,
    indexed: bool,
) -> AppResult<()> {
    tx.execute(
        "INSERT INTO files(path, mtime_ns, size, sha256, indexed) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(path) DO UPDATE SET mtime_ns = ?2, size = ?3, sha256 = ?4, indexed = ?5",
        params![rel, mtime_ns, size as i64, sha, indexed],
    )
    .map_err(db_err)?;
    Ok(())
}

/// 増分（または空 DB への全投入）を 1 トランザクションで行う。
fn sync_db(conn: &mut Connection, vault: &Vault, db: Db, limit: usize) -> AppResult<Stats> {
    let mut failed = Vec::new();
    let disk = scan(vault, db, &mut failed);
    let mut stats = Stats {
        scanned: disk.len(),
        failed,
        ..Stats::default()
    };
    let tx = conn.transaction().map_err(db_err)?;
    let mut known: HashMap<String, (i64, i64, String, bool)> = HashMap::new();
    {
        let mut st = tx
            .prepare("SELECT path, mtime_ns, size, sha256, indexed FROM files")
            .map_err(db_err)?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, bool>(4)?),
                ))
            })
            .map_err(db_err)?;
        for row in rows {
            let (p, v) = row.map_err(db_err)?;
            known.insert(p, v);
        }
    }
    let present: HashSet<&str> = disk.iter().map(|f| f.rel.as_str()).collect();
    for f in &disk {
        if let Some((m, s, _, _)) = known.get(&f.rel)
            && *m == f.mtime_ns
            && *s == f.size as i64
        {
            stats.unchanged += 1;
            continue;
        }
        if stats.changed >= limit {
            stats.incomplete = true;
            break;
        }
        if f.size > MAX_FILE_BYTES {
            remove_path(&tx, &f.rel)?;
            upsert_file(&tx, &f.rel, f.mtime_ns, f.size, "", false)?;
            stats.skipped_large.push(f.rel.clone());
            stats.changed += 1;
            continue;
        }
        // 走査時の判定を信頼せず、検索・閲覧と同じ現物照合で読み直す（役割・経路・サイズ・rev）
        let checked = vault.read_verified(&f.rel).and_then(|v| {
            if db.holds(v.role) && v.size <= MAX_FILE_BYTES {
                Ok(v)
            } else {
                Err(AppError::config("役割またはサイズが走査時と異なります"))
            }
        });
        let v = match checked {
            Ok(v) => v,
            Err(e) => {
                stats.failed.push(format!("{}: {}", f.rel, e.message));
                // 旧い内容を残さない（files 行も消すので次回は Fast Path に乗らず再試行される）
                remove_path(&tx, &f.rel)?;
                tx.execute("DELETE FROM files WHERE path = ?1", [&f.rel])
                    .map_err(db_err)?;
                continue;
            }
        };
        if let Some((_, _, old_sha, true)) = known.get(&f.rel)
            && *old_sha == v.rev
        {
            upsert_file(&tx, &f.rel, v.mtime_ns, v.size, &v.rev, true)?;
            stats.unchanged += 1;
            continue;
        }
        remove_path(&tx, &f.rel)?;
        index_file(&tx, &v)?;
        upsert_file(&tx, &f.rel, v.mtime_ns, v.size, &v.rev, true)?;
        stats.changed += 1;
    }
    let mut gone: Vec<&String> = known
        .keys()
        .filter(|p| !present.contains(p.as_str()))
        .collect();
    gone.sort();
    for p in gone {
        remove_path(&tx, p)?;
        tx.execute("DELETE FROM files WHERE path = ?1", [p])
            .map_err(db_err)?;
        stats.removed += 1;
    }
    stats.chunks = tx
        .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
        .map_err(db_err)?;
    if !stats.failed.is_empty() {
        stats.incomplete = true;
    }
    tx.commit().map_err(db_err)?;
    if stats.changed + stats.removed >= OPTIMIZE_THRESHOLD {
        conn.execute("INSERT INTO fts(fts) VALUES ('optimize')", [])
            .map_err(db_err)?;
    }
    Ok(stats)
}

/// 別 DB で全構築 → `integrity_check` ＋件数照合 → 原子的置換。
fn rebuild_db(dir: &Path, vault: &Vault, db: Db) -> AppResult<Stats> {
    let target = dir.join(db.file());
    let tmp = dir.join(format!("{}.tmp-{}", db.file(), ulid::Ulid::new()));
    let result = (|| -> AppResult<Stats> {
        let mut conn = open_rw(&tmp)?;
        create_schema(&conn)?;
        let stats = sync_db(&mut conn, vault, db, usize::MAX)?;
        if !stats.failed.is_empty() {
            return Err(AppError::runtime(format!(
                "{} 件を読めないため全再構築を中止し、既存の索引を保持しました: {}",
                stats.failed.len(),
                stats.failed.join("; ")
            )));
        }
        let ok: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(db_err)?;
        if ok != "ok" {
            return Err(AppError::runtime(format!("integrity_check 失敗: {ok}")));
        }
        conn.execute("INSERT INTO fts(fts) VALUES ('integrity-check')", [])
            .map_err(|e| AppError::runtime(format!("FTS integrity-check 失敗: {e}")))?;
        let indexed: i64 = conn
            .query_row("SELECT count(*) FROM files WHERE indexed = 1", [], |r| {
                r.get(0)
            })
            .map_err(db_err)?;
        let notes: i64 = conn
            .query_row("SELECT count(*) FROM notes", [], |r| r.get(0))
            .map_err(db_err)?;
        let sec0: i64 = conn
            .query_row("SELECT count(*) FROM chunks WHERE sec = 0", [], |r| {
                r.get(0)
            })
            .map_err(db_err)?;
        // DB 内の整合に加え、走査結果（索引対象 = 走査数 − サイズ上限超過）とも照合する
        let expected = stats.scanned - stats.skipped_large.len();
        if indexed != notes || notes != sec0 || stats.chunks < sec0 || indexed as usize != expected
        {
            return Err(AppError::runtime(format!(
                "件数照合に失敗しました（scanned={expected}, files={indexed}, notes={notes}, sec_0={sec0}, chunks={}）",
                stats.chunks
            )));
        }
        conn.execute("INSERT INTO fts(fts) VALUES ('optimize')", [])
            .map_err(db_err)?;
        drop(conn);
        set_mode(&tmp, 0o600);
        fs::rename(&tmp, &target)?;
        let _ = fs::remove_file(dir.join(format!("{}-journal", db.file())));
        Ok(stats)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(dir.join(format!(
            "{}-journal",
            tmp.file_name().unwrap_or_default().to_string_lossy()
        )));
    }
    result
}

/// 書込系コマンドの直後に待つ索引ロックの上限。
const AUTO_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// 書込系コマンド成功後の自動増分索引（索引が無ければ作成する）。
///
/// 失敗・ロック競合でも書込自体は成功のまま、警告だけを返す。
/// 戻り値は（状態ラベル, 警告）。呼び出し側は `notes` ロックを解放済みであること。
pub fn auto_refresh(vault: &Vault) -> (&'static str, Vec<String>) {
    const HINT: &str = "`brain reindex` で反映してください";
    match refresh(vault, false, false) {
        Ok(Some(out)) => {
            let mut w: Vec<String> = out
                .warnings
                .into_iter()
                .map(|m| format!("索引の自動更新: {m}"))
                .collect();
            if out.code != 0 {
                w.push(format!("索引の自動更新が未完了です（{HINT}）"));
                ("incomplete", w)
            } else {
                ("updated", w)
            }
        }
        Ok(None) => (
            "skipped",
            vec![format!(
                "索引を他のプロセスが更新中のため自動更新を省略しました（{HINT}）"
            )],
        ),
        Err(e) => (
            "failed",
            vec![format!(
                "索引を自動更新できませんでした（書込は完了しています。{HINT}）: {}",
                e.message
            )],
        ),
    }
}

/// 走査結果と索引の `files` 表に差があるか（読取専用。追加・変更・削除のいずれか）。
fn is_stale(vault: &Vault, db: Db, path: &Path) -> AppResult<bool> {
    let conn = open_ro(path)?;
    let mut known: HashMap<String, (i64, i64)> = HashMap::new();
    let mut st = conn
        .prepare("SELECT path, mtime_ns, size FROM files")
        .map_err(db_err)?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
        .map_err(db_err)?;
    for row in rows {
        let (p, v) = row.map_err(db_err)?;
        known.insert(p, v);
    }
    let disk = scan(vault, db, &mut Vec::new());
    Ok(disk.len() != known.len()
        || disk
            .iter()
            .any(|f| known.get(&f.rel) != Some(&(f.mtime_ns, f.size as i64))))
}

/// `brain find` の直前に、CLI を通さない編集を索引へ取り込む（差分があるときだけ書く）。
///
/// Markdown は書き換えず、中断操作の復旧もしない（中断中は更新せず、検索側の警告に任せる）。
/// 索引が無い・スキーマ版が違う場合も何もせず、検索側のエラーに任せる。
/// 更新できなければ古い索引のまま検索させ、その旨の警告を返す。
pub fn refresh_if_stale(vault: &Vault, dbs: &[Db]) -> Option<String> {
    let stale: Vec<(Db, PathBuf)> = dbs
        .iter()
        .filter_map(|&db| read_path(vault, db).map(|p| (db, p)))
        .filter(|(db, p)| is_stale(vault, *db, p).unwrap_or(false))
        .collect();
    if stale.is_empty() || !oplog::pending_paths(vault).is_empty() {
        return None;
    }
    let reason = match update_stale(vault, &stale) {
        Ok(None) => return None,
        Ok(Some(reason)) => reason,
        Err(e) => e.message,
    };
    Some(format!(
        "索引が古いため、最近の追加・変更が結果に出ない可能性があります（`brain reindex` を実行してください）: {reason}"
    ))
}

/// 古い DB だけを増分更新する。最新にできなければ理由を返す。
fn update_stale(vault: &Vault, stale: &[(Db, PathBuf)]) -> AppResult<Option<String>> {
    let busy = || Ok(Some("他のプロセスが更新中です".to_string()));
    // 複数ファイル更新の途中を索引に載せないよう、書き手のロックも取る（検索を待たせないため待機は有限）
    let Some(_notes) = vault.try_lock("notes", AUTO_LOCK_WAIT)? else {
        return busy();
    };
    if !oplog::pending_paths(vault).is_empty() {
        return Ok(None);
    }
    let mut failed = 0;
    for (db, path) in stale {
        let lock = path.with_file_name("index.lock");
        let Some(_lock) = FileLock::try_acquire_for(&lock, AUTO_LOCK_WAIT)? else {
            return busy();
        };
        let stats = sync_db(&mut open_rw(path)?, vault, *db, MAX_CHANGES_PER_RUN)?;
        if stats.incomplete && stats.failed.is_empty() {
            return Ok(Some("変更が多く、1 回では反映しきれませんでした".into()));
        }
        failed += stats.failed.len();
    }
    Ok((failed > 0).then(|| format!("{failed} 件を読めません")))
}

/// `brain reindex [--full]`。
pub fn run(vault: &Vault, full: bool) -> AppResult<Output> {
    Ok(refresh(vault, full, true)?.expect("blocking lock always acquires"))
}

/// 索引更新の本体。`wait` が偽なら索引ロックを短時間だけ待ち、取れなければ `None`。
fn refresh(vault: &Vault, full: bool, wait: bool) -> AppResult<Option<Output>> {
    // 中断した複数ファイル更新を書き手のロック下で先に完了させ、中途状態を索引に載せない
    let mut warnings = {
        let _notes = vault.lock("notes")?;
        oplog::recover(vault)?
    };
    let dir = write_dir(vault)?;
    let lock_path = dir.join("index.lock");
    let _lock = if wait {
        FileLock::acquire(&lock_path)?
    } else {
        match FileLock::try_acquire_for(&lock_path, AUTO_LOCK_WAIT)? {
            Some(l) => l,
            None => return Ok(None),
        }
    };
    let mut data = serde_json::Map::new();
    let mut human = Vec::new();
    let mut code = 0u8;
    let mut any_full = full;
    for db in [Db::Main, Db::Sources] {
        let path = dir.join(db.file());
        let needs_full = full
            || !path.is_file()
            || Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map(|c| !schema_ok(&c))
                .unwrap_or(true);
        let stats = if needs_full {
            any_full = true;
            rebuild_db(&dir, vault, db)?
        } else {
            let mut conn = open_rw(&path)?;
            sync_db(&mut conn, vault, db, MAX_CHANGES_PER_RUN)?
        };
        if stats.incomplete {
            warnings.push(format!(
                "{}: 増分上限 {MAX_CHANGES_PER_RUN} 件に達したため途中で停止しました（再実行してください）",
                db.label()
            ));
        }
        if !stats.failed.is_empty() {
            code = 4;
            warnings.push(format!(
                "{}: {} 件を索引できませんでした（未完了）: {}",
                db.label(),
                stats.failed.len(),
                stats.failed.join("; ")
            ));
        }
        for p in &stats.skipped_large {
            warnings.push(format!(
                "{p}: {MAX_FILE_BYTES} バイト上限を超えるため索引しません"
            ));
        }
        human.push(format!(
            "{}: {} files（変更 {} / 削除 {} / 不変 {}）, {} chunks",
            db.label(),
            stats.scanned,
            stats.changed,
            stats.removed,
            stats.unchanged,
            stats.chunks
        ));
        data.insert(
            db.label().to_string(),
            serde_json::to_value(&stats).expect("stats serialize"),
        );
    }
    data.insert(
        "mode".into(),
        json!(if any_full { "full" } else { "incremental" }),
    );
    data.insert("dir".into(), json!(dir.to_string_lossy()));
    Ok(Some(
        Output::new("reindex", serde_json::Value::Object(data), human.join("\n"))
            .with_warnings(warnings)
            .with_code(code),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_key_folds_and_strips_md() {
        assert_eq!(name_key("Ｒｕｓｔ メモ.md"), "rust メモ");
        assert_eq!(link_target("[[設計書|別名]]").as_deref(), Some("設計書"));
        assert_eq!(link_target("[[a#見出し]]").as_deref(), Some("a"));
        assert_eq!(link_target("plain"), None);
    }

    #[test]
    fn schema_creates_and_contentless_delete_works() {
        let conn = Connection::open_in_memory().unwrap();
        create_schema(&conn).unwrap();
        assert!(schema_ok(&conn));
        conn.execute(
            "INSERT INTO fts(rowid, meta, heading, body) VALUES (1, '', '', ?1)",
            [index_text("交通費精算 getUserName")],
        )
        .unwrap();
        let hit = |q: &str| -> i64 {
            conn.query_row("SELECT count(*) FROM fts WHERE fts MATCH ?1", [q], |r| {
                r.get(0)
            })
            .unwrap()
        };
        assert_eq!(hit("\"精算\""), 1);
        assert_eq!(hit("\"算\"*"), 1);
        assert_eq!(hit("\"getusername\""), 1);
        assert_eq!(hit("\"user\""), 1);
        conn.execute("DELETE FROM fts WHERE rowid = 1", []).unwrap();
        assert_eq!(hit("\"精算\""), 0);
    }
}
