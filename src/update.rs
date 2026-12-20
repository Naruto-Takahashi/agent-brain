//! CAS 楽観ロックによる更新と時間軸操作（`note update` / `correct` / `supersede` / `retract` / `mv`）。
//!
//! - 対象は `notes/` のみ（`inbox/`・`journal/`・`sources/`・`local/` は拒否）。
//! - OS 排他ロック → `--expected-rev` 照合 → 同一ディレクトリの一時ファイル経由で原子的置換。
//! - 不一致時は上書きせず `local/conflicts/` へ退避し、終了コード `3`。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, FmValue, Parsed, render, set_keys};
use crate::note::validate_title;
use crate::output::Output;
use crate::vault::{
    FileLock, Role, Target, Vault, atomic_replace, create_new, now_iso, resolve_actor, sha256_hex,
    today, validate_date,
};
use serde_json::json;
use std::fs;

/// 凍結状態（内容の更新を受け付けない）。
const FROZEN: [&str; 2] = ["superseded", "retracted"];

const REINDEX_HINT: &str = "`brain reindex` で索引へ反映してください";

struct Locked {
    _lock: FileLock,
    target: Target,
    data: Vec<u8>,
    rev: String,
}

fn lock_note(vault: &Vault, spec: &str) -> AppResult<Locked> {
    let lock = vault.lock("notes")?;
    let target = vault.resolve_target(spec)?;
    if target.role != Role::Notes {
        return Err(AppError::config(format!(
            "{} は {} 領域です（更新できるのは {}/ のみ）",
            target.rel,
            target.role.label(),
            vault.config.folders.notes
        )));
    }
    let data = fs::read(&target.abs)?;
    let rev = sha256_hex(&data);
    Ok(Locked {
        _lock: lock,
        target,
        data,
        rev,
    })
}

fn status_of(data: &[u8]) -> AppResult<Option<String>> {
    match frontmatter::parse(data) {
        Parsed::Ok { fm, .. } => Ok(fm.get_str("status")),
        Parsed::Plain { .. } => Ok(None),
        Parsed::Broken(e) => Err(AppError::config(format!("frontmatter が壊れています: {e}"))),
    }
}

fn id_of(data: &[u8]) -> Option<String> {
    match frontmatter::parse(data) {
        Parsed::Ok { fm, .. } => fm.get_str("id"),
        _ => None,
    }
}

fn ensure_not_frozen(l: &Locked) -> AppResult<()> {
    if let Some(s) = status_of(&l.data)?
        && FROZEN.contains(&s.as_str())
    {
        return Err(AppError::config(format!(
            "{} は status: {s} で凍結されています",
            l.target.rel
        )));
    }
    Ok(())
}

/// rev 不一致：送信内容を `local/conflicts/` へ退避し、終了コード 3 の結果を返す。
fn conflict(
    vault: &Vault,
    command: &'static str,
    l: &Locked,
    expected: &str,
    attempted: &[u8],
) -> AppResult<Output> {
    let dir = vault.local_dir().join("conflicts");
    let name = format!(
        "{}-{}.md",
        chrono::Local::now().format("%Y%m%dT%H%M%S"),
        ulid::Ulid::new()
    );
    let path = dir.join(&name);
    create_new(&path, attempted)?;
    let saved = vault.rel(&path);
    let msg = format!(
        "rev が一致しません（expected {expected}, current {}）。上書きせず {saved} へ退避しました。`brain read` で最新を取得し直してください",
        l.rev
    );
    Ok(Output::new(
        command,
        json!({
            "conflict": true,
            "path": l.target.rel,
            "expected_rev": expected,
            "current_rev": l.rev,
            "saved_to": saved,
        }),
        msg.clone(),
    )
    .with_code(3)
    .with_warnings(vec![msg]))
}

/// 入力本文から新しいファイル内容を作る。
///
/// 入力が frontmatter で始まる場合はファイル全体として扱い（`id` の変更は禁止）、
/// そうでなければ既存 frontmatter を保持して本文のみ置換する。
fn compose(old: &[u8], input: &str) -> AppResult<Vec<u8>> {
    let mut input = input.to_string();
    if !input.ends_with('\n') {
        input.push('\n');
    }
    let starts_fm = input.starts_with("---\n") || input.starts_with("---\r\n");
    if starts_fm {
        match frontmatter::parse(input.as_bytes()) {
            Parsed::Ok { fm, .. } => {
                let old_id = id_of(old);
                if old_id.is_some() && fm.get_str("id") != old_id {
                    return Err(AppError::config("frontmatter の id は変更できません"));
                }
                Ok(input.into_bytes())
            }
            Parsed::Broken(e) => Err(AppError::config(format!(
                "入力の frontmatter が壊れています: {e}"
            ))),
            Parsed::Plain { .. } => Ok(input.into_bytes()),
        }
    } else {
        let header_len = match frontmatter::split(old) {
            frontmatter::Split::Some { body, .. } => old.len() - body.len(),
            _ => 0,
        };
        let mut out = old[..header_len].to_vec();
        out.extend_from_slice(input.as_bytes());
        Ok(out)
    }
}

fn with_keys(data: &[u8], updates: &[(&str, Option<FmValue>)]) -> AppResult<Vec<u8>> {
    set_keys(data, updates)
        .map_err(|e| AppError::config(format!("frontmatter を更新できません: {e}")))
}

fn s(v: impl Into<String>) -> Option<FmValue> {
    Some(FmValue::Str(v.into()))
}

fn written(command: &'static str, t: &Target, content: &[u8], extra: serde_json::Value) -> Output {
    let rev = sha256_hex(content);
    let mut data = json!({
        "path": t.rel,
        "rev": rev,
        "reindex": REINDEX_HINT,
    });
    if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            d.insert(k.clone(), v.clone());
        }
    }
    Output::new(command, data, format!("{} (rev {rev})", t.rel))
}

/// `brain note update`：CAS 更新（`updated` を付与）。
pub fn update(vault: &Vault, spec: &str, expected: &str, input: &str) -> AppResult<Output> {
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "note.update", &l, expected, input.as_bytes());
    }
    ensure_not_frozen(&l)?;
    let new = compose(&l.data, input)?;
    let new = if id_of(&l.data).is_some() || matches!(frontmatter::parse(&new), Parsed::Ok { .. }) {
        with_keys(&new, &[("updated", s(now_iso()))])?
    } else {
        new // L0 は L0 のまま（勝手に frontmatter を付けない）
    };
    atomic_replace(&l.target.abs, &new)?;
    Ok(written("note.update", &l.target, &new, json!({})))
}

/// `brain correct`：誤記訂正（同一ノート更新＋`updated`/`verified_at`）。
pub fn correct(vault: &Vault, spec: &str, expected: &str, input: &str) -> AppResult<Output> {
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "correct", &l, expected, input.as_bytes());
    }
    ensure_not_frozen(&l)?;
    let new = compose(&l.data, input)?;
    let new = with_keys(
        &new,
        &[("updated", s(now_iso())), ("verified_at", s(today()))],
    )?;
    atomic_replace(&l.target.abs, &new)?;
    Ok(written("correct", &l.target, &new, json!({})))
}

/// `brain supersede`：新ノート作成＋旧ノートを `superseded` で凍結（旧 `until` = 新 `effective`）。
#[allow(clippy::too_many_arguments)]
pub fn supersede(
    vault: &Vault,
    spec: &str,
    expected: &str,
    title: &str,
    effective: Option<&str>,
    by: Option<&str>,
    input: &str,
) -> AppResult<Output> {
    validate_title(title)?;
    let effective = match effective {
        Some(e) => {
            validate_date(e)?;
            e.to_string()
        }
        None => today(),
    };
    let by = resolve_actor(by)?;
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "supersede", &l, expected, input.as_bytes());
    }
    ensure_not_frozen(&l)?;
    let old_title = l.target.stem();
    if old_title == title {
        return Err(AppError::config("新しいタイトルが旧タイトルと同じです"));
    }
    let (kind, tags, project) = match frontmatter::parse(&l.data) {
        Parsed::Ok { fm, .. } => (
            fm.get_str("type").unwrap_or_else(|| "note".into()),
            fm.get_list("tags"),
            fm.get_str("project").unwrap_or_default(),
        ),
        _ => ("note".into(), Vec::new(), String::new()),
    };
    let id = ulid::Ulid::new().to_string();
    let now = now_iso();
    let fm = render(&[
        ("id", FmValue::Str(id.clone())),
        ("type", FmValue::Str(kind)),
        ("tags", FmValue::List(tags)),
        ("status", FmValue::Str("active".into())),
        ("created", FmValue::Str(now.clone())),
        ("effective", FmValue::Str(effective.clone())),
        (
            "supersedes",
            FmValue::List(vec![format!("[[{old_title}]]")]),
        ),
        ("project", FmValue::Str(project)),
        ("by", FmValue::Str(by)),
    ]);
    let mut body = input.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    let new_path = vault.notes_dir().join(format!("{title}.md"));
    let new_content = format!("{fm}{body}");
    create_new(&new_path, new_content.as_bytes())?;
    let old_new = with_keys(
        &l.data,
        &[
            ("status", s("superseded")),
            ("superseded_by", s(format!("[[{title}]]"))),
            ("until", s(effective.clone())),
            ("updated", s(now)),
        ],
    )?;
    if let Err(e) = atomic_replace(&l.target.abs, &old_new) {
        // 旧ノートを凍結できなければ新ノートを取り消す
        let _ = fs::remove_file(&new_path);
        return Err(e);
    }
    let new_rel = vault.rel(&new_path);
    let new_rev = sha256_hex(new_content.as_bytes());
    let old_rev = sha256_hex(&old_new);
    Ok(Output::new(
        "supersede",
        json!({
            "old": {"path": l.target.rel, "rev": old_rev, "status": "superseded", "until": effective},
            "new": {"id": id, "path": new_rel, "rev": new_rev, "effective": effective},
            "reindex": REINDEX_HINT,
        }),
        format!("{} → {new_rel}", l.target.rel),
    ))
}

/// `brain retract`：`status: retracted`（理由を `retracted_reason` に記録）。
pub fn retract(vault: &Vault, spec: &str, expected: &str, reason: &str) -> AppResult<Output> {
    if reason.trim().is_empty() {
        return Err(AppError::config("--reason が空です"));
    }
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "retract", &l, expected, reason.as_bytes());
    }
    ensure_not_frozen(&l)?;
    let new = with_keys(
        &l.data,
        &[
            ("status", s("retracted")),
            ("retracted_reason", s(reason.trim())),
            ("updated", s(now_iso())),
        ],
    )?;
    atomic_replace(&l.target.abs, &new)?;
    Ok(written(
        "retract",
        &l.target,
        &new,
        json!({"status": "retracted"}),
    ))
}

/// `brain mv`：リネーム＋旧タイトルを `aliases` へ追加（他ファイル・`sources/` は書き換えない）。
pub fn mv(vault: &Vault, spec: &str, new_title: &str) -> AppResult<Output> {
    validate_title(new_title)?;
    let l = lock_note(vault, spec)?;
    let old_title = l.target.stem();
    if old_title == new_title {
        return Err(AppError::config("新しいタイトルが現在と同じです"));
    }
    let dir = l
        .target
        .abs
        .parent()
        .ok_or_else(|| AppError::runtime("親ディレクトリがありません"))?
        .to_path_buf();
    let new_path = dir.join(format!("{new_title}.md"));
    if new_path.exists() {
        return Err(AppError::conflict(format!(
            "既に存在します: {}",
            vault.rel(&new_path)
        )));
    }
    let mut aliases = match frontmatter::parse(&l.data) {
        Parsed::Ok { fm, .. } => fm.get_list("aliases"),
        Parsed::Plain { .. } => Vec::new(),
        Parsed::Broken(e) => {
            return Err(AppError::config(format!("frontmatter が壊れています: {e}")));
        }
    };
    if !aliases.contains(&old_title) {
        aliases.push(old_title.clone());
    }
    let new = with_keys(
        &l.data,
        &[
            ("aliases", Some(FmValue::List(aliases.clone()))),
            ("updated", s(now_iso())),
        ],
    )?;
    atomic_replace(&l.target.abs, &new)?;
    // hard_link は既存なら失敗する（上書きしない原子的リネーム）
    fs::hard_link(&l.target.abs, &new_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::conflict(format!("既に存在します: {}", vault.rel(&new_path)))
        } else {
            AppError::from(e)
        }
    })?;
    fs::remove_file(&l.target.abs)?;
    let rel = vault.rel(&new_path);
    let rev = sha256_hex(&new);
    Ok(Output::new(
        "mv",
        json!({
            "from": l.target.rel,
            "path": rel,
            "rev": rev,
            "aliases": aliases,
            "reindex": REINDEX_HINT,
        }),
        format!("{} → {rel}", l.target.rel),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_body_only_keeps_frontmatter() {
        let old = b"---\nid: 01J\ncustom: x\n---\nold body\n";
        let out = compose(old, "new body").unwrap();
        assert_eq!(out, b"---\nid: 01J\ncustom: x\n---\nnew body\n");
    }

    #[test]
    fn compose_full_file_cannot_change_id() {
        let old = b"---\nid: 01J\n---\nold\n";
        assert!(compose(old, "---\nid: 01K\n---\nx").is_err());
        assert!(compose(old, "---\nid: 01J\ntags: [a]\n---\nx").is_ok());
        assert!(compose(old, "---\nid: [1\n---\nx").is_err());
    }
}
