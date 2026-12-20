//! 複数ファイル更新の操作記録（`.brain/ops/<ulid>.json`）。
//!
//! `supersede`・`mv` のように複数ファイルへ跨る更新は、最終内容を含む操作記録を先に永続化してから
//! 適用し、完了後に記録を消す。途中で中断しても、次に `notes` ロックを取った書き手
//! （更新系コマンド・`reindex`）が同じ記録を冪等に再適用（ロールフォワード）して整合させる。
//! 読取専用の `find` は未完了記録に関わるパスを公開しない。

use crate::error::{AppError, AppResult, Kind};
use crate::vault::{Vault, atomic_replace, publish_new, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// 1 ファイルの最終内容。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Write {
    pub path: String,
    pub content: String,
    /// 新規作成（既存かつ内容が異なれば競合）。
    pub create: bool,
}

/// 削除対象（記録時点の rev と一致する場合のみ削除）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Remove {
    pub path: String,
    pub rev: String,
}

/// 操作記録。`writes` を順に適用した後に `removes` を適用する。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Op {
    pub kind: String,
    pub writes: Vec<Write>,
    #[serde(default)]
    pub removes: Vec<Remove>,
}

impl Op {
    fn paths(&self) -> impl Iterator<Item = &String> {
        self.writes
            .iter()
            .map(|w| &w.path)
            .chain(self.removes.iter().map(|r| &r.path))
    }
}

fn dir(vault: &Vault) -> PathBuf {
    vault.state_dir().join("ops")
}

fn records(vault: &Vault) -> Vec<(PathBuf, Option<Op>)> {
    let Ok(rd) = fs::read_dir(dir(vault)) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Option<Op>)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| {
            let op = fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Op>(&b).ok());
            (p, op)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 未完了の操作記録に関わるパス（読取専用の検索が公開を控える対象）。
pub fn pending_paths(vault: &Vault) -> BTreeSet<String> {
    records(vault)
        .into_iter()
        .filter_map(|(_, op)| op)
        .flat_map(|op| op.paths().cloned().collect::<Vec<_>>())
        .collect()
}

/// 記録を冪等に適用する。失敗時は適用済みの書込数とエラーを返す。
fn apply(vault: &Vault, op: &Op) -> Result<Vec<String>, (usize, AppError)> {
    let mut warnings = Vec::new();
    for (i, w) in op.writes.iter().enumerate() {
        let abs = vault.root.join(&w.path);
        let res = match fs::read(&abs) {
            Ok(cur) if cur == w.content.as_bytes() => Ok(()),
            Ok(_) if w.create => Err(AppError::conflict(format!("既に存在します: {}", w.path))),
            Ok(_) => atomic_replace(&abs, w.content.as_bytes()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                publish_new(&abs, w.content.as_bytes())
            }
            Err(e) => Err(AppError::from(e)),
        };
        res.map_err(|e| (i, e))?;
    }
    for r in &op.removes {
        let abs = vault.root.join(&r.path);
        match fs::read(&abs) {
            Ok(cur) if sha256_hex(&cur) == r.rev => {
                fs::remove_file(&abs).map_err(|e| (op.writes.len(), AppError::from(e)))?;
            }
            Ok(_) => warnings.push(format!(
                "{}: 操作記録以降に変更されているため削除しませんでした",
                r.path
            )),
            Err(_) => {}
        }
    }
    Ok(warnings)
}

/// 記録を永続化してから適用し、完了したら記録を消す（呼び出し側が `notes` ロックを保持）。
pub fn run(vault: &Vault, op: &Op) -> AppResult<Vec<String>> {
    let d = dir(vault);
    fs::create_dir_all(&d)?;
    let path = d.join(format!("{}.json", ulid::Ulid::new()));
    let body = serde_json::to_vec(op).map_err(|e| AppError::runtime(e.to_string()))?;
    publish_new(&path, &body)?;
    match apply(vault, op) {
        Ok(w) => {
            fs::remove_file(&path)?;
            Ok(w)
        }
        // 最初の書込で失敗（何も適用していない）なら記録を破棄して素直に失敗を返す
        Err((0, e)) => {
            let _ = fs::remove_file(&path);
            Err(e)
        }
        // 途中まで適用済み：記録を残し、次の書き手がロールフォワードする
        Err((_, e)) => Err(AppError::new(
            e.kind,
            format!(
                "{}（操作記録を残しました。次回の更新・reindex で復旧します）",
                e.message
            ),
        )),
    }
}

/// 未完了の記録をロールフォワードする（呼び出し側が `notes` ロックを保持）。
pub fn recover(vault: &Vault) -> AppResult<Vec<String>> {
    let mut warnings = Vec::new();
    for (path, op) in records(vault) {
        let Some(op) = op else {
            warnings.push(format!("{}: 操作記録を解析できません", path.display()));
            continue;
        };
        match apply(vault, &op) {
            Ok(w) => {
                warnings.extend(w);
                warnings.push(format!("中断された {} を復旧しました", op.kind));
                fs::remove_file(&path)?;
            }
            Err((0, e)) if e.kind == Kind::Conflict => {
                // 何も適用していない段階で競合：操作を破棄する
                warnings.push(format!(
                    "中断された {} を破棄しました: {}",
                    op.kind, e.message
                ));
                fs::remove_file(&path)?;
            }
            Err((_, e)) => return Err(e),
        }
    }
    Ok(warnings)
}
