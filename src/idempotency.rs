//! `--key` によるローカル冪等記録（`.brain/idempotency.json`）。
//!
//! 発行元（`by`）別のキーと入力ハッシュを記録し、同一入力の再送は既存 ID を返し、
//! 異内容は競合（終了コード 3）とする。

use crate::error::{AppError, AppResult};
use crate::vault::{Vault, sha256_hex};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub id: String,
    pub path: String,
    pub input_sha256: String,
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

/// キー指定時は冪等記録の下で `create` を実行する。キー無しなら単に実行する。
pub fn with_key(
    vault: &Vault,
    kind: &str,
    by: &str,
    key: Option<&str>,
    input_sha256: &str,
    create: impl FnOnce() -> AppResult<(String, String)>,
) -> AppResult<Outcome> {
    let Some(key) = key else {
        let (id, path) = create()?;
        return Ok(Outcome::Created(Record {
            id,
            path,
            input_sha256: input_sha256.to_string(),
        }));
    };
    if key.is_empty() {
        return Err(AppError::config("--key が空です"));
    }
    let state = vault.state_dir();
    let locks = state.join("locks");
    fs::create_dir_all(&locks)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(locks.join("idempotency.lock"))?;
    lock.lock_exclusive()
        .map_err(|e| AppError::runtime(format!("冪等記録のロックに失敗: {e}")))?;

    let store_path: PathBuf = state.join("idempotency.json");
    let mut store: Store = match fs::read(&store_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| {
            AppError::runtime(format!("{} が壊れています: {e}", store_path.display()))
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
        Err(e) => return Err(e.into()),
    };
    store.schema_version = 1;
    let entry_key = format!("{kind}|{by}|{key}");
    if let Some(rec) = store.entries.get(&entry_key) {
        let result = if rec.input_sha256 == input_sha256 {
            Ok(Outcome::Replayed(rec.clone()))
        } else {
            Err(AppError::conflict(format!(
                "--key {key:?}（by {by}）は異なる内容で既に使用済みです（既存 ID: {}）",
                rec.id
            )))
        };
        let _ = FileExt::unlock(&lock);
        return result;
    }
    let (id, path) = create()?;
    let rec = Record {
        id,
        path,
        input_sha256: input_sha256.to_string(),
    };
    store.entries.insert(entry_key, rec.clone());
    let tmp = state.join(format!("idempotency.json.tmp-{}", std::process::id()));
    fs::write(
        &tmp,
        serde_json::to_vec_pretty(&store).expect("store serializes"),
    )?;
    fs::rename(&tmp, &store_path)?;
    let _ = FileExt::unlock(&lock);
    Ok(Outcome::Created(rec))
}
