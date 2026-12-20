//! `--key` によるローカル冪等記録（`.brain/idempotency.json`）。
//!
//! 発行元（`by`）別のキーと入力ハッシュを記録し、同一入力の再送は既存 ID を返し、
//! 異内容は競合（終了コード 3）とする。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{Parsed, parse};
use crate::vault::{Vault, atomic_write, sha256_hex};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
enum State {
    /// ID とパスを予約済みで、ファイルの公開が完了したか未確認。
    Pending,
    #[default]
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub path: String,
    pub input_sha256: String,
    #[serde(default)]
    state: State,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    schema_version: u32,
    #[serde(default)]
    entries: BTreeMap<String, Record>,
}

pub enum Outcome {
    Created(Record),
    Replayed(Record),
}

/// 入力の正規ハッシュ（部品を NUL 区切りで連結）。
pub fn input_hash(parts: &[&str]) -> String {
    sha256_hex(parts.join("\0").as_bytes())
}

/// 既存ファイルが保留記録（ID・種別）と整合するか。
fn matches_record(vault: &Vault, file: &Path, id: &str, kind: &str) -> bool {
    let Some(data) = vault.read_file(file) else {
        return false;
    };
    let Parsed::Ok { fm, .. } = parse(&data) else {
        return false;
    };
    fm.get_str("id").as_deref() == Some(id) && fm.get_str("type").as_deref() == Some(kind)
}

fn save(store: &Store, path: &Path) -> AppResult<()> {
    atomic_write(
        path,
        &serde_json::to_vec_pretty(store).expect("store serializes"),
        None,
    )
}

/// `dir/<ulid>.md` を Create-only で作る。`key` 指定時は冪等記録の下で実行する。
///
/// 記録は「保留（ID・パス・入力ハッシュ）→ ファイルの原子的公開 → 確定」の順で永続化する。
/// 途中で失敗した再送は、保留状態と実ファイルの整合を確認して別 ID を作らずに確定する。
pub fn create_record(
    vault: &Vault,
    kind: &str,
    by: &str,
    key: Option<&str>,
    input_sha256: &str,
    dir: &Path,
    render: impl Fn(&str) -> String,
) -> AppResult<Outcome> {
    let make = |id: String, path: String| Record {
        id,
        path,
        input_sha256: input_sha256.to_string(),
        state: State::Done,
    };
    let Some(key) = key else {
        let (id, path) = vault.create_with_ulid(dir, render)?;
        return Ok(Outcome::Created(make(id, vault.rel(&path))));
    };
    if key.is_empty() {
        return Err(AppError::config("--key が空です"));
    }
    let state_dir = vault.state_dir();
    let locks = state_dir.join("locks");
    vault.create_dir_all(&locks)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(locks.join("idempotency.lock"))?;
    lock.lock_exclusive()
        .map_err(|e| AppError::runtime(format!("冪等記録のロックに失敗: {e}")))?;

    let store_path: PathBuf = state_dir.join("idempotency.json");
    let mut store: Store = match fs::read(&store_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            AppError::runtime(format!("{} が壊れています: {e}", store_path.display()))
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
        Err(e) => return Err(e.into()),
    };
    store.schema_version = 1;
    let entry_key = format!("{kind}|{by}|{key}");

    let (mut rec, resumed) = match store.entries.get(&entry_key) {
        Some(rec) if rec.input_sha256 != input_sha256 => {
            return Err(AppError::conflict(format!(
                "--key {key:?}（by {by}）は異なる内容で既に使用済みです（既存 ID: {}）",
                rec.id
            )));
        }
        Some(rec) if rec.state == State::Done => return Ok(Outcome::Replayed(rec.clone())),
        Some(rec) => (rec.clone(), true),
        None => {
            let id = ulid::Ulid::new().to_string();
            let path = vault.rel(&dir.join(format!("{id}.md")));
            let rec = Record {
                id,
                path,
                input_sha256: input_sha256.to_string(),
                state: State::Pending,
            };
            store.entries.insert(entry_key.clone(), rec.clone());
            save(&store, &store_path)?;
            (rec, false)
        }
    };

    let file = vault.path(&rec.path);
    let mut replayed = false;
    match vault.create_new(&file, render(&rec.id).as_bytes()) {
        Ok(()) => {}
        // 保留中に公開済み（記録の確定だけが漏れた）なら、記録と実ファイルの整合を確認して採用する。
        Err(e) if resumed && e.kind == crate::error::Kind::Conflict => {
            if !matches_record(vault, &file, &rec.id, kind) {
                return Err(AppError::conflict(format!(
                    "保留中の記録と既存ファイルが一致しません（id・type を確認）: {}",
                    rec.path
                )));
            }
            replayed = true;
        }
        Err(e) => return Err(e),
    }
    rec.state = State::Done;
    store.entries.insert(entry_key, rec.clone());
    save(&store, &store_path)?;
    Ok(if replayed {
        Outcome::Replayed(rec)
    } else {
        Outcome::Created(rec)
    })
}
