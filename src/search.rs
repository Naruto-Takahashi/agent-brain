//! `brain find`：FTS5 検索（検索自体は `mode=ro`。直前に古い索引だけを増分更新する）。
//!
//! - クエリは正規化済みトークンを引用・バインドして生成（生 FTS5 構文は通さない）。
//! - ゼロヒット時の段階緩和 L0 → L1 → L2 → L3 と緩和表示。
//! - 複数クエリ × チャネルの順位ベース RRF、ノート集約（最良節＋次点ポインタ）。
//! - Bi-Temporal：`superseded` は最新 `active` 後継へリダイレクト、`retracted`/`archived`/期限切れ/未来発効は除外。
//! - 出力直前に現物の役割・状態・`rev` を照合し、1,500 tok 相当の予算を厳守する。

use crate::error::{AppError, AppResult};
use crate::index::{self, Db, db_err, name_key};
use crate::oplog;
use crate::output::Output;
use crate::textnorm::{Level, edit_distance, est_tokens, fold, match_expr, snippet_terms};
use crate::vault::Vault;
use chrono::NaiveDate;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

/// Tier 1 の固定予算（トークン概算）。
pub const FIND_BUDGET: usize = 1500;
/// カード上限。
pub const MAX_CARDS: usize = 10;
/// 一部の語しか一致しない緩和段階（L2・L3）のカード上限（無関係な候補で予算を使わない）。
/// 文章での検索はこの段階で当たることが多く、3 件では実 Vault の recall@5 が下がったため 5 件とする。
const MAX_PARTIAL_CARDS: usize = 5;
/// `related` 上限。
pub const MAX_RELATED: usize = 3;
/// `ambiguities` 上限。
const MAX_AMBIGUITIES: usize = 3;
/// 予算超過時にクエリを再掲する最大文字数。
const QUERY_ECHO_CHARS: usize = 40;
/// 警告の上限（超過分は件数のみ）。
const MAX_WARNINGS: usize = 3;
/// RRF の定数 k。
const RRF_K: f64 = 60.0;
/// 1 チャネルあたりの候補上限。
const CHANNEL_LIMIT: i64 = 200;
/// 後継リダイレクトの最大段数。
const MAX_REDIRECT: usize = 16;
/// スニペットの最大文字数。
const SNIPPET_CHARS: usize = 160;

/// 検索オプション。
#[derive(Debug, Clone)]
pub struct Opts {
    pub queries: Vec<String>,
    pub scope_all: bool,
    pub as_of: NaiveDate,
    pub limit: usize,
    pub budget: usize,
}

/// 検索結果カード。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Card {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub origin: &'static str,
    pub trust: &'static str,
    pub section: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_section: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replaced_from: Vec<String>,
    pub rev: String,
}

/// 1-hop グラフの関連ノート（本体ランキングとは別枠）。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Related {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    /// 根拠辺の起点（検索上位のノート）。
    pub via: String,
    /// `out`（via → path へのリンク）または `in`（path → via へのリンク）。
    pub direction: &'static str,
}

/// 検索結果。
#[derive(Debug, Clone)]
pub struct Outcome {
    pub cards: Vec<Card>,
    pub related: Vec<Related>,
    pub level: Level,
    pub ambiguities: Vec<Value>,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct NoteRow {
    path: String,
    uid: Option<String>,
    title: String,
    level: String,
    typ: Option<String>,
    status: Option<String>,
    effective: Option<String>,
    until: Option<String>,
    superseded_by: Option<String>,
    graduated_to: Option<String>,
    fresh: Option<String>,
    rev: String,
}

enum Elig {
    Ok(f64),
    Redirect,
    Excluded,
}

fn parse_date(s: &Option<String>) -> Option<NaiveDate> {
    s.as_deref()
        .and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
}

/// 状態・有効期間から検索適格性と状態係数を決める。
fn classify(row: &NoteRow, as_of: NaiveDate) -> Elig {
    let status = row.status.as_deref().unwrap_or("");
    if matches!(status, "retracted" | "archived") {
        return Elig::Excluded;
    }
    if parse_date(&row.effective).is_some_and(|e| e > as_of) {
        return Elig::Excluded; // 未来発効
    }
    let expired = parse_date(&row.until).is_some_and(|u| u <= as_of);
    // 機械チェックへ卒業したルール（後継ノートを持たない）は通常検索から外す
    if status == "superseded" && row.superseded_by.is_none() && row.graduated_to.is_some() {
        return Elig::Excluded;
    }
    if status == "superseded" {
        // as-of 時点で有効期間内なら当時の版として返す
        return if parse_date(&row.until).is_some() && !expired {
            Elig::Ok(1.0)
        } else {
            Elig::Redirect
        };
    }
    if expired {
        return Elig::Excluded;
    }
    let w = match (row.typ.as_deref(), status) {
        (_, "draft") => 0.65,
        (Some("project"), "paused" | "done" | "dropped") => 0.8,
        _ if row.level == "L0" || row.level == "broken" => 0.65,
        _ => 1.0,
    };
    Elig::Ok(w)
}

/// リダイレクトの終点として認める版か。
///
/// 現在時点では `active`（status 省略を含む）の後継、歴史時点では `--as-of` が有効期間内の
/// `superseded` 版（`classify` が `Ok` を返した場合）だけを終点とし、`draft` 等では止めない。
fn resolves_redirect(row: &NoteRow) -> bool {
    matches!(row.status.as_deref(), None | Some("active" | "superseded"))
}

fn freshness(row: &NoteRow, as_of: NaiveDate) -> f64 {
    match parse_date(&row.fresh) {
        Some(d) if (as_of - d).num_days() > 365 => 0.9,
        _ => 1.0,
    }
}

/// 検索元 DB。
struct Source {
    db: Db,
    conn: Connection,
    vault: Vault,
    /// 未完了の複数ファイル更新に関わるパス（公開しない）。
    pending: Rc<BTreeSet<String>>,
    rows: HashMap<String, Option<NoteRow>>,
    /// 現物と一致しないため除外した件数（パスは診断にも出さない）。
    stale: usize,
}

impl Source {
    fn new(db: Db, conn: Connection, vault: &Vault, pending: Rc<BTreeSet<String>>) -> Self {
        Self {
            db,
            conn,
            vault: vault.clone(),
            pending,
            rows: HashMap::new(),
            stale: 0,
        }
    }

    /// 索引行を現物照合して返す。候補・リダイレクト経路・関連のすべてがこれを通る。
    ///
    /// 実体の役割（`read_verified`）が DB の担当と一致し、ファイル全体の rev が索引時と同一の
    /// 場合だけ索引上の状態・有効期間・本文を信頼する。それ以外は古い索引由来として除外する。
    fn row(&mut self, path: &str) -> AppResult<Option<NoteRow>> {
        if let Some(r) = self.rows.get(path) {
            return Ok(r.clone());
        }
        let r = self.indexed_row(path)?.filter(|row| {
            let ok = !self.pending.contains(path)
                && self
                    .vault
                    .read_verified(path)
                    .is_ok_and(|v| self.db.holds(v.role) && v.rev == row.rev);
            if !ok {
                self.stale += 1;
            }
            ok
        });
        self.rows.insert(path.to_string(), r.clone());
        Ok(r)
    }

    fn indexed_row(&self, path: &str) -> AppResult<Option<NoteRow>> {
        let r = self
            .conn
            .query_row(
                "SELECT path, uid, title, level, type, status, effective, until, superseded_by, fresh, rev, graduated_to
                 FROM notes WHERE path = ?1",
                [path],
                |r| {
                    Ok(NoteRow {
                        path: r.get(0)?,
                        uid: r.get(1)?,
                        title: r.get(2)?,
                        level: r.get(3)?,
                        typ: r.get(4)?,
                        status: r.get(5)?,
                        effective: r.get(6)?,
                        until: r.get(7)?,
                        superseded_by: r.get(8)?,
                        fresh: r.get(9)?,
                        rev: r.get(10)?,
                        graduated_to: r.get(11)?,
                    })
                },
            )
            .optional()
            .map_err(db_err)?;
        Ok(r)
    }

    fn paths_by_name(&self, key: &str) -> AppResult<Vec<String>> {
        let mut st = self
            .conn
            .prepare_cached(
                "SELECT DISTINCT path FROM names WHERE name = ?1 AND kind IN ('title','alias','path') ORDER BY path",
            )
            .map_err(db_err)?;
        let rows = st
            .query_map([key], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
    }

    /// `superseded` から最新の有効後継を辿る。
    fn successor(&mut self, start: &NoteRow, as_of: NaiveDate) -> Result<String, String> {
        let mut cur = start.clone();
        let mut visited = BTreeSet::from([start.path.clone()]);
        for _ in 0..MAX_REDIRECT {
            let Some(target) = cur.superseded_by.clone() else {
                return Err(format!("{}: superseded_by がありません", start.path));
            };
            let mut paths = self
                .paths_by_name(&name_key(&target))
                .map_err(|e| e.message)?;
            // パス形式のリンク（`[[30-notes/案件/題|題]]`）が改名等で外れたら、題名で一意なら辿る
            if paths.is_empty()
                && let Some((_, base)) = target.rsplit_once('/')
            {
                paths = self.paths_by_name(&name_key(base)).map_err(|e| e.message)?;
            }
            let next = match paths.as_slice() {
                [] => return Err(format!("{}: 後継が見つかりません", start.path)),
                [p] => p.clone(),
                many => {
                    return Err(format!(
                        "{}: 後継が分岐しています（{} 件）",
                        start.path,
                        many.len()
                    ));
                }
            };
            if !visited.insert(next.clone()) {
                return Err(format!("{}: 後継が循環しています", start.path));
            }
            let Some(row) = self.row(&next).map_err(|e| e.message)? else {
                return Err(format!("{}: 後継が索引にありません", start.path));
            };
            match classify(&row, as_of) {
                Elig::Ok(_) if resolves_redirect(&row) => return Ok(next),
                Elig::Ok(_) => {
                    return Err(format!(
                        "{}: 後継が active ではありません（status: {}）",
                        start.path,
                        row.status.as_deref().unwrap_or("-")
                    ));
                }
                Elig::Redirect => cur = row,
                Elig::Excluded => {
                    return Err(format!(
                        "{}: 後継が無効（撤回・期限切れ等）です",
                        start.path
                    ));
                }
            }
        }
        Err(format!("{}: 後継の段数が上限を超えました", start.path))
    }
}

/// 1 チャネルの順位付き候補（節番号 `sec`。メタ・名前チャネルでは無し）。
struct ChannelList {
    src: usize,
    weight: f64,
    hits: Vec<(String, Option<i64>)>,
}

fn fts_hits(conn: &Connection, expr: &str) -> AppResult<Vec<(String, Option<i64>)>> {
    let mut st = conn
        .prepare_cached(
            // 同順位は rowid ではなく (path, sec) で決定論的に並べる（増分・全再構築で同一結果）
            "SELECT c.path, c.sec FROM (SELECT rowid AS rid, rank FROM fts WHERE fts MATCH ?1) f
             JOIN chunks c ON c.id = f.rid ORDER BY f.rank, c.path, c.sec LIMIT ?2",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map(params![expr, CHANNEL_LIMIT], |r| {
            Ok((r.get::<_, String>(0)?, Some(r.get::<_, i64>(1)?)))
        })
        .map_err(db_err)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
}

fn name_hits(
    conn: &Connection,
    keys: &[String],
    kinds: &str,
) -> AppResult<Vec<(String, Option<i64>)>> {
    let mut out = Vec::new();
    let sql = format!(
        "SELECT DISTINCT path FROM names WHERE name = ?1 AND kind IN ({kinds}) ORDER BY path"
    );
    let mut st = conn.prepare(&sql).map_err(db_err)?;
    for k in keys {
        let rows = st
            .query_map([k], |r| r.get::<_, String>(0))
            .map_err(db_err)?;
        for p in rows {
            let p = p.map_err(db_err)?;
            if !out.iter().any(|(q, _): &(String, Option<i64>)| *q == p) {
                out.push((p, None));
            }
        }
    }
    Ok(out)
}

fn fuzzy_name_hits(conn: &Connection, query: &str) -> AppResult<Vec<(String, Option<i64>)>> {
    let q = name_key(query);
    if q.chars().count() < 3 {
        return Ok(Vec::new());
    }
    let mut st = conn
        .prepare("SELECT path, name FROM names WHERE kind IN ('title','alias') ORDER BY path, name")
        .map_err(db_err)?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(db_err)?;
    let mut scored: Vec<(usize, String)> = Vec::new();
    for row in rows {
        let (p, name) = row.map_err(db_err)?;
        let d = edit_distance(&q, &name);
        if d <= 1 && !scored.iter().any(|(_, x)| *x == p) {
            scored.push((d, p));
        }
    }
    scored.sort();
    Ok(scored.into_iter().map(|(_, p)| (p, None)).collect())
}

/// 緩和段階ごとのチャネル候補を集める。
fn collect(sources: &[Source], queries: &[String], level: Level) -> AppResult<Vec<ChannelList>> {
    let mut lists = Vec::new();
    for (qi, q) in queries.iter().enumerate() {
        let a_q = if qi == 0 { 1.0 } else { 0.8 };
        for (si, s) in sources.iter().enumerate() {
            match level {
                Level::L0 | Level::L1 => {
                    let Some(e) = match_expr(q, level) else {
                        continue;
                    };
                    for (col, b_c) in [("meta", 1.2), ("heading", 1.0), ("body", 1.0)] {
                        let mut hits = fts_hits(&s.conn, &format!("{{{col}}} : ({e})"))?;
                        if col == "meta" {
                            // メタ行（sec_0）はスニペット根拠にしない
                            hits.iter_mut().for_each(|h| h.1 = None);
                        }
                        lists.push(ChannelList {
                            src: si,
                            weight: a_q * b_c,
                            hits,
                        });
                    }
                    // 名前完全一致・タグチャネル
                    let names = name_hits(&s.conn, &[name_key(q)], "'title','alias','path'")?;
                    lists.push(ChannelList {
                        src: si,
                        weight: a_q * 1.5,
                        hits: names,
                    });
                    let tags: Vec<String> = q.split_whitespace().map(name_key).collect();
                    let tag_hits = name_hits(&s.conn, &tags, "'tag'")?;
                    lists.push(ChannelList {
                        src: si,
                        weight: a_q * 0.8,
                        hits: tag_hits,
                    });
                }
                Level::L2 => {
                    let Some(e) = match_expr(q, level) else {
                        continue;
                    };
                    let mut hits = fts_hits(&s.conn, &format!("{{meta}} : ({e})"))?;
                    hits.iter_mut().for_each(|h| h.1 = None);
                    lists.push(ChannelList {
                        src: si,
                        weight: a_q * 1.2,
                        hits,
                    });
                }
                Level::L3 => {
                    let hits = fuzzy_name_hits(&s.conn, q)?;
                    lists.push(ChannelList {
                        src: si,
                        weight: a_q * 1.5,
                        hits,
                    });
                }
            }
        }
    }
    Ok(lists)
}

type Key = (usize, String);

struct Fused {
    scores: BTreeMap<Key, f64>,
    chunk_scores: HashMap<Key, BTreeMap<i64, f64>>,
    replaced_from: HashMap<Key, BTreeSet<String>>,
    ambiguities: BTreeMap<String, String>,
}

/// 順位ベース RRF（Σ a_q·b_c / (60 + r)）でノート単位に統合する。
fn fuse(sources: &mut [Source], lists: &[ChannelList], as_of: NaiveDate) -> AppResult<Fused> {
    let mut f = Fused {
        scores: BTreeMap::new(),
        chunk_scores: HashMap::new(),
        replaced_from: HashMap::new(),
        ambiguities: BTreeMap::new(),
    };
    for list in lists {
        let src = &mut sources[list.src];
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut rank = 0usize;
        for (path, chunk) in &list.hits {
            let Some(row) = src.row(path)? else { continue };
            let (target, own) = match classify(&row, as_of) {
                Elig::Ok(_) => (path.clone(), true),
                Elig::Redirect => match src.successor(&row, as_of) {
                    Ok(succ) => (succ, false),
                    Err(reason) => {
                        f.ambiguities.insert(path.clone(), reason);
                        continue;
                    }
                },
                Elig::Excluded => continue,
            };
            let key = (list.src, target.clone());
            if !own {
                f.replaced_from
                    .entry(key.clone())
                    .or_default()
                    .insert(path.clone());
            }
            let first = seen.insert(target.clone());
            if first {
                rank += 1;
            }
            let contrib = list.weight / (RRF_K + rank as f64);
            if first {
                *f.scores.entry(key.clone()).or_insert(0.0) += contrib;
            }
            if own && let Some(cid) = chunk {
                let e = f
                    .chunk_scores
                    .entry(key)
                    .or_default()
                    .entry(*cid)
                    .or_insert(0.0);
                *e = e.max(contrib);
            }
        }
    }
    Ok(f)
}

fn chunk_text(conn: &Connection, path: &str, sec: i64) -> AppResult<Option<(i64, String, String)>> {
    conn.query_row(
        "SELECT sec, heading, text FROM chunks WHERE path = ?1 AND sec = ?2",
        params![path, sec],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(db_err)
}

fn first_body_chunk(conn: &Connection, path: &str) -> AppResult<Option<(i64, String, String)>> {
    conn.query_row(
        "SELECT sec, heading, text FROM chunks WHERE path = ?1 ORDER BY (sec = 0), sec LIMIT 1",
        [path],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
    .map_err(db_err)
}

fn next_heading(
    conn: &Connection,
    path: &str,
    sec: i64,
    heading: &str,
) -> AppResult<Option<String>> {
    conn.query_row(
        "SELECT heading FROM chunks WHERE path = ?1 AND sec > ?2 AND heading != '' AND heading != ?3 ORDER BY sec LIMIT 1",
        params![path, sec.max(0), heading],
        |r| r.get(0),
    )
    .optional()
    .map_err(db_err)
}

/// `chunks` 原文から照合語を含む行を抜き出す（Rust 側抽出）。
pub fn snippet(text: &str, terms: &[String]) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    for line in &lines {
        let f = fold(line);
        for t in terms {
            if let Some(pos) = f.find(t.as_str()) {
                let idx = f[..pos].chars().count();
                return window(line, idx, f.chars().count());
            }
        }
    }
    lines
        .first()
        .map(|l| window(l, 0, l.chars().count()))
        .unwrap_or_default()
}

fn window(line: &str, match_idx: usize, folded_len: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    if chars.len() <= SNIPPET_CHARS {
        return line.to_string();
    }
    let idx = match_idx * chars.len() / folded_len.max(1);
    let start = idx
        .saturating_sub(SNIPPET_CHARS / 4)
        .min(chars.len() - SNIPPET_CHARS);
    let end = start + SNIPPET_CHARS;
    let mut s = String::new();
    if start > 0 {
        s.push('…');
    }
    s.extend(&chars[start..end]);
    if end < chars.len() {
        s.push('…');
    }
    s
}

fn open_sources(
    vault: &Vault,
    scope_all: bool,
    warnings: &mut Vec<String>,
) -> AppResult<Vec<Source>> {
    let main = index::read_path(vault, Db::Main).ok_or_else(|| {
        AppError::config("索引がありません。先に `brain reindex` を実行してください")
    })?;
    let pending = Rc::new(oplog::pending_paths(vault));
    if !pending.is_empty() {
        warnings.push(
            "中断された更新があります（次の更新系コマンドまたは `brain reindex` で復旧）。関係するノートは表示しません"
                .into(),
        );
    }
    let mut out = vec![Source::new(
        Db::Main,
        index::open_ro(&main)?,
        vault,
        pending.clone(),
    )];
    if scope_all {
        match index::read_path(vault, Db::Sources) {
            Some(p) => out.push(Source::new(
                Db::Sources,
                index::open_ro(&p)?,
                vault,
                pending,
            )),
            None => warnings.push("sources.db がありません（`brain reindex` で作成）".into()),
        }
    }
    Ok(out)
}

impl Outcome {
    /// 出力に現れるすべてのノート参照（カード・`replaced_from`・`related`・`ambiguities`）。
    pub fn referenced_paths(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |p: &str| {
            if !out.iter().any(|x| x == p) {
                out.push(p.to_string());
            }
        };
        for c in &self.cards {
            push(&c.path);
            c.replaced_from.iter().for_each(|p| push(p));
        }
        self.related.iter().for_each(|r| push(&r.path));
        self.ambiguities
            .iter()
            .filter_map(|a| a["path"].as_str())
            .for_each(&mut push);
        out
    }
}

/// 全語の一致が無く、一部の語・似た名前だけで拾った段階か。
fn is_partial(level: Level) -> bool {
    matches!(level, Level::L2 | Level::L3)
}

/// 検索本体（`find` と `eval` で共有）。
pub fn search(vault: &Vault, opts: &Opts) -> AppResult<Outcome> {
    let queries: Vec<String> = opts
        .queries
        .iter()
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .collect();
    if queries.is_empty() {
        return Err(AppError::config("クエリが空です"));
    }
    let mut warnings = Vec::new();
    let mut sources = open_sources(vault, opts.scope_all, &mut warnings)?;
    let mut level = Level::L0;
    let mut fused = None;
    for l in [Level::L0, Level::L1, Level::L2, Level::L3] {
        let lists = collect(&sources, &queries, l)?;
        let f = fuse(&mut sources, &lists, opts.as_of)?;
        level = l;
        let empty = f.scores.is_empty();
        fused = Some(f);
        if !empty {
            break;
        }
    }
    let fused = fused.expect("at least one level ran");

    // 状態・鮮度係数を掛け、決定論的タイブレーク（uid → path）で整列
    let mut ranked: Vec<(Key, f64, String)> = Vec::new();
    for (key, s) in &fused.scores {
        let Some(row) = sources[key.0].row(&key.1)? else {
            continue;
        };
        let w = match classify(&row, opts.as_of) {
            Elig::Ok(w) => w,
            _ => continue,
        };
        let tie = row.uid.clone().unwrap_or_default();
        ranked.push((key.clone(), s * w * freshness(&row, opts.as_of), tie));
    }
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.1.cmp(&b.0.1))
    });

    let terms: Vec<String> = queries.iter().flat_map(|q| snippet_terms(q)).collect();
    let partial = is_partial(level);
    let limit = opts.limit.clamp(
        1,
        if partial {
            MAX_PARTIAL_CARDS
        } else {
            MAX_CARDS
        },
    );
    let mut used = 40usize; // 外枠のオーバーヘッド
    let mut truncated = false;
    let mut cards: Vec<Card> = Vec::new();
    let mut seed_keys: Vec<Key> = Vec::new();
    for (key, score, _) in &ranked {
        if cards.len() >= limit {
            break;
        }
        let src = &mut sources[key.0];
        let Some(row) = src.row(&key.1)? else {
            continue;
        };
        let best = fused.chunk_scores.get(key).and_then(|m| {
            m.iter()
                .max_by(|a, b| {
                    a.1.partial_cmp(b.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then(b.0.cmp(a.0))
                })
                .map(|(id, _)| *id)
        });
        let chunk = match best {
            Some(sec) => chunk_text(&src.conn, &key.1, sec)?,
            None => None,
        }
        .or(first_body_chunk(&src.conn, &key.1)?);
        let (sec, heading, text) = chunk.unwrap_or((0, String::new(), String::new()));
        let next = next_heading(&src.conn, &key.1, sec, &heading)?;
        let role = vault.role_of(&key.1);
        let card = Card {
            path: key.1.clone(),
            id: row.uid.clone(),
            title: row.title.clone(),
            score: (score * 1e6).round() / 1e6,
            status: row.status.clone(),
            origin: role.label(),
            trust: if role.untrusted() {
                "untrusted"
            } else {
                "trusted"
            },
            section: heading,
            snippet: snippet(&text, &terms),
            next_section: next,
            replaced_from: fused
                .replaced_from
                .get(key)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default(),
            rev: row.rev.clone(),
        };
        let cost = est_tokens(&serde_json::to_string(&card).expect("card serializes"));
        if used + cost > opts.budget {
            truncated = true;
            break;
        }
        used += cost;
        if src.db == Db::Main {
            seed_keys.push(key.clone());
        }
        cards.push(card);
    }

    let mut related = Vec::new();
    if !truncated {
        let in_results: BTreeSet<String> = cards.iter().map(|c| c.path.clone()).collect();
        for r in related_notes(&mut sources[0], &seed_keys, &in_results, opts.as_of)? {
            let cost = est_tokens(&serde_json::to_string(&r).expect("related serializes"));
            if used + cost > opts.budget {
                truncated = true;
                break;
            }
            used += cost;
            related.push(r);
            if related.len() >= MAX_RELATED {
                break;
            }
        }
    }

    let stale: usize = sources.iter().map(|s| s.stale).sum();
    if stale > 0 {
        warnings.push(format!(
            "索引作成後に変更・移動された {stale} 件を除外しました（`brain reindex` を推奨）"
        ));
    }
    let ambiguities = fused
        .ambiguities
        .iter()
        .take(MAX_AMBIGUITIES)
        .map(|(p, r)| json!({"path": p, "reason": r}))
        .collect();
    Ok(Outcome {
        cards,
        related,
        level,
        ambiguities,
        truncated,
        warnings,
    })
}

/// 字句検索上位 3 件を種に 1-hop の `[[wikilink]]` 近傍をハブ減衰付きで返す。
fn related_notes(
    src: &mut Source,
    seeds: &[Key],
    exclude: &BTreeSet<String>,
    as_of: NaiveDate,
) -> AppResult<Vec<Related>> {
    let mut cand: BTreeMap<String, (f64, String, &'static str)> = BTreeMap::new();
    for (_, seed) in seeds.iter().take(3) {
        let mut edges: Vec<(String, &'static str)> = Vec::new();
        let outs: Vec<String> = {
            let mut st = src
                .conn
                .prepare_cached("SELECT target FROM links WHERE src = ?1 ORDER BY target")
                .map_err(db_err)?;
            st.query_map([seed], |r| r.get(0))
                .map_err(db_err)?
                .collect::<Result<_, _>>()
                .map_err(db_err)?
        };
        for t in outs {
            for p in src.paths_by_name(&t)? {
                edges.push((p, "out"));
            }
        }
        let ins: Vec<String> = {
            let mut st = src
                .conn
                .prepare_cached(
                    "SELECT DISTINCT l.src FROM links l JOIN names n ON n.name = l.target
                     WHERE n.path = ?1 AND n.kind IN ('title','alias','path') ORDER BY l.src",
                )
                .map_err(db_err)?;
            st.query_map([seed], |r| r.get(0))
                .map_err(db_err)?
                .collect::<Result<_, _>>()
                .map_err(db_err)?
        };
        edges.extend(ins.into_iter().map(|p| (p, "in")));
        for (p, dir) in edges {
            if p == *seed || exclude.contains(&p) {
                continue;
            }
            let Some(row) = src.row(&p)? else { continue };
            if !matches!(classify(&row, as_of), Elig::Ok(_)) {
                continue;
            }
            let degree: i64 = src
                .conn
                .query_row(
                    "SELECT (SELECT count(*) FROM links WHERE src = ?1) +
                            (SELECT count(*) FROM links l JOIN names n ON n.name = l.target
                             WHERE n.path = ?1 AND n.kind IN ('title','alias','path'))",
                    [&p],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            let w = 1.0 / (std::f64::consts::E + degree as f64).ln();
            let e = cand.entry(p).or_insert((0.0, seed.clone(), dir));
            e.0 += w;
        }
    }
    let mut v: Vec<(String, (f64, String, &'static str))> = cand.into_iter().collect();
    v.sort_by(|a, b| {
        b.1.0
            .partial_cmp(&a.1.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut out = Vec::new();
    for (path, (_, via, direction)) in v.into_iter().take(MAX_RELATED * 2) {
        let Some(row) = src.row(&path)? else {
            continue;
        };
        out.push(Related {
            path,
            id: row.uid,
            title: row.title,
            via,
            direction,
        });
    }
    Ok(out)
}

/// `brain find`。
pub fn run(vault: &Vault, opts: &Opts) -> AppResult<Output> {
    let dbs: &[Db] = if opts.scope_all {
        &[Db::Main, Db::Sources]
    } else {
        &[Db::Main]
    };
    let stale = index::refresh_if_stale(vault, dbs);
    let mut o = search(vault, opts)?;
    // 件数・予算で削られにくいよう先頭に置く
    o.warnings.splice(0..0, stale);
    if o.warnings.len() > MAX_WARNINGS {
        let rest = o.warnings.len() - MAX_WARNINGS;
        o.warnings.truncate(MAX_WARNINGS);
        o.warnings.push(format!("ほか {rest} 件の警告"));
    }
    // 直列化後の出力全体（JSON・人間向け＋stderr 警告、クエリの再掲を含む）で予算を厳守する。
    // 超過時は related → カード → ambiguities → 警告 → クエリ再掲の順に削る。
    let mut queries = opts.queries.clone();
    let mut shortened = false;
    loop {
        let out = render(opts, &o, &queries);
        let warn: usize = out
            .warnings
            .iter()
            .map(|w| est_tokens(&format!("warning: {w}\n")))
            .sum();
        let cost = est_tokens(&out.json_string()).max(est_tokens(&out.human) + warn);
        if cost <= opts.budget {
            return Ok(out);
        }
        o.truncated = true;
        if o.related.pop().is_some() || o.cards.pop().is_some() || o.ambiguities.pop().is_some() {
            continue;
        }
        if o.warnings.pop().is_some() {
            continue;
        }
        if !shortened {
            shortened = true;
            queries = queries
                .iter()
                .map(|q| match q.char_indices().nth(QUERY_ECHO_CHARS) {
                    Some((i, _)) => format!("{}…", &q[..i]),
                    None => q.clone(),
                })
                .collect();
            continue;
        }
        if queries.is_empty() {
            return Ok(out);
        }
        queries.clear();
    }
}

fn render(opts: &Opts, o: &Outcome, queries: &[String]) -> Output {
    let mut human = String::new();
    if is_partial(o.level) {
        human.push_str(&format!(
            "※ すべての語に一致するノートはありません。{}\n",
            if o.cards.is_empty() {
                String::new()
            } else {
                format!(
                    "一部だけが一致する候補を示します: {}（{}）",
                    o.level.label(),
                    o.level.describe()
                )
            }
        ));
    } else if o.level != Level::L0 {
        human.push_str(&format!(
            "※ ゼロヒットのため緩和しました: {}（{}）\n",
            o.level.label(),
            o.level.describe()
        ));
    }
    if o.cards.is_empty() && !is_partial(o.level) {
        human.push_str("該当なし\n");
    }
    for (i, c) in o.cards.iter().enumerate() {
        let sec = if c.section.is_empty() {
            String::new()
        } else {
            format!(" § {}", c.section)
        };
        human.push_str(&format!("[{}] {}{sec}\n", i + 1, c.path));
        if !c.snippet.is_empty() {
            human.push_str(&format!("    {}\n", c.snippet));
        }
        if !c.replaced_from.is_empty() {
            human.push_str(&format!(
                "    replaced_from: {}\n",
                c.replaced_from.join(", ")
            ));
        }
        if let Some(n) = &c.next_section {
            human.push_str(&format!(
                "    次点: brain read {} --section {n:?}\n",
                c.path
            ));
        }
    }
    if !o.related.is_empty() {
        human.push_str("related:\n");
        for r in &o.related {
            let arrow = if r.direction == "out" { "←" } else { "→" };
            human.push_str(&format!("  - {} ({arrow} {})\n", r.path, r.via));
        }
    }
    for a in &o.ambiguities {
        human.push_str(&format!(
            "ambiguity: {}\n",
            a["reason"].as_str().unwrap_or("")
        ));
    }
    if o.truncated {
        human.push_str("（予算上限のため打ち切り）\n");
    }
    let data = json!({
        "queries": queries,
        "queries_total": opts.queries.len(),
        "scope": if opts.scope_all { "all" } else { "notes" },
        "as_of": opts.as_of.format("%Y-%m-%d").to_string(),
        "relaxation": {
            "level": o.level.label(),
            "relaxed": o.level != Level::L0,
            "description": o.level.describe(),
        },
        "results": o.cards,
        "related": o.related,
        "ambiguities": o.ambiguities,
        "truncated": o.truncated,
        "budget_tokens": opts.budget,
    });
    Output::new("find", data, human).with_warnings(o.warnings.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(status: Option<&str>, effective: Option<&str>, until: Option<&str>) -> NoteRow {
        NoteRow {
            path: "notes/x.md".into(),
            uid: None,
            title: "x".into(),
            level: "L2".into(),
            typ: Some("note".into()),
            status: status.map(str::to_string),
            effective: effective.map(str::to_string),
            until: until.map(str::to_string),
            superseded_by: None,
            graduated_to: None,
            fresh: None,
            rev: String::new(),
        }
    }

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn bi_temporal_classification() {
        let today = d("2026-12-21");
        assert!(
            matches!(classify(&row(Some("active"), None, None), today), Elig::Ok(w) if w == 1.0)
        );
        assert!(
            matches!(classify(&row(Some("draft"), None, None), today), Elig::Ok(w) if w == 0.65)
        );
        assert!(matches!(
            classify(&row(Some("retracted"), None, None), today),
            Elig::Excluded
        ));
        assert!(matches!(
            classify(&row(Some("archived"), None, None), today),
            Elig::Excluded
        ));
        assert!(matches!(
            classify(&row(None, Some("2027-01-01"), None), today),
            Elig::Excluded
        ));
        assert!(matches!(
            classify(&row(None, None, Some("2026-12-01")), today),
            Elig::Excluded
        ));
        assert!(matches!(
            classify(&row(Some("superseded"), None, Some("2026-12-21")), today),
            Elig::Redirect
        ));
        // as-of が有効期間内なら当時の版を返す
        assert!(matches!(
            classify(
                &row(Some("superseded"), None, Some("2026-12-21")),
                d("2026-06-01")
            ),
            Elig::Ok(_)
        ));
    }

    #[test]
    fn graduated_rule_is_excluded_not_redirected() {
        let today = d("2026-12-21");
        let mut r = row(Some("superseded"), None, None);
        r.graduated_to = Some("_brain/checks/x.toml".into());
        assert!(matches!(classify(&r, today), Elig::Excluded));
        // 後継ノートがあるなら従来どおりリダイレクト
        r.superseded_by = Some("新".into());
        assert!(matches!(classify(&r, today), Elig::Redirect));
    }

    #[test]
    fn snippet_picks_matching_line() {
        let text = "一行目\n交通費の精算手順について\n三行目";
        assert_eq!(snippet(text, &["精算".into()]), "交通費の精算手順について");
        assert_eq!(snippet(text, &["zzz".into()]), "一行目");
        let long = format!("{}精算{}", "あ".repeat(300), "い".repeat(300));
        let s = snippet(&long, &["精算".into()]);
        assert!(s.contains("精算"));
        assert!(s.chars().count() <= SNIPPET_CHARS + 2);
    }
}
