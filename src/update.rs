//! CAS 楽観ロックによる更新と時間軸操作（`note update` / `note edit` / `correct` / `supersede` / `retract` / `mv`）。
//!
//! - 対象は `notes/` のみ（`inbox/`・`journal/`・`sources/`・`local/` は拒否）。
//! - OS 排他ロック → `--expected-rev` 照合 → 同一ディレクトリの一時ファイル経由で原子的置換。
//! - 不一致時は上書きせず `local/conflicts/` へ退避し、終了コード `3`。
//! - 複数ファイルに跨る `supersede`・`mv` は操作記録（`oplog`）経由で適用し、中断時は次の書き手が復旧する。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, FmValue, Parsed, render, set_keys};
use crate::note::validate_title;
use crate::oplog::{self, Op, Remove, Write};
use crate::output::Output;
use crate::vault::{
    FileLock, Role, Target, Vault, atomic_replace, now_iso, resolve_actor, sha256_hex, today,
    validate_date,
};
use serde_json::json;
use std::path::PathBuf;

/// 凍結状態（内容の更新を受け付けない）。
const FROZEN: [&str; 2] = ["superseded", "retracted"];

struct Locked {
    _lock: FileLock,
    target: Target,
    data: Vec<u8>,
    rev: String,
    /// ロック取得時に復旧した中断操作の報告。
    recovered: Vec<String>,
}

fn lock_note(vault: &Vault, spec: &str) -> AppResult<Locked> {
    let lock = vault.lock("notes")?;
    // 前回中断した複数ファイル更新を、同じロック下で先に完了させる
    let recovered = oplog::recover(vault)?;
    let target = vault.resolve_target(spec)?;
    if target.role != Role::Notes {
        return Err(AppError::config(format!(
            "{} は {} 領域です（更新できるのは {} のみ）",
            target.rel,
            target.role.label(),
            vault.config.folders.notes.display()
        )));
    }
    let v = vault.read_verified(&target.rel)?;
    Ok(Locked {
        _lock: lock,
        target,
        data: v.data,
        rev: v.rev,
        recovered,
    })
}

fn utf8(data: Vec<u8>, what: &str) -> AppResult<String> {
    String::from_utf8(data).map_err(|_| AppError::config(format!("{what} が UTF-8 ではありません")))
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
    vault.create_new(&path, attempted)?;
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
    });
    if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            d.insert(k.clone(), v.clone());
        }
    }
    Output::new(command, data, format!("{} (rev {rev})", t.rel))
}

/// `updated` の新しい値。既存が日付だけ（`YYYY-MM-DD`）のノートでは、その書式を保つ。
fn updated_value(old: &[u8]) -> Option<FmValue> {
    let date_only = match frontmatter::parse(old) {
        Parsed::Ok { fm, .. } => fm
            .get_str("updated")
            .is_some_and(|u| u.len() == 10 && validate_date(&u).is_ok()),
        _ => false,
    };
    s(if date_only { today() } else { now_iso() })
}

/// `text` 内で `old` が現れる位置（重なりも数える）。
fn occurrences(text: &str, old: &str) -> Vec<usize> {
    let step = old.chars().next().map_or(1, char::len_utf8);
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = text.get(from..).and_then(|t| t.find(old)) {
        out.push(from + i);
        from += i + step;
    }
    out
}

/// `brain note edit`：ファイル全体（frontmatter を含む）で 1 か所だけに一致する文字列を置換する。
///
/// 本文全体を送り直さずに済むよう、予算で切り詰められた `read` の結果からでも安全に更新できる。
pub fn edit(vault: &Vault, spec: &str, expected: &str, old: &str, new: &str) -> AppResult<Output> {
    if old.is_empty() {
        return Err(AppError::config("--old が空です"));
    }
    if old == new {
        return Err(AppError::config("--old と --new が同じです"));
    }
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "note.edit", &l, expected, new.as_bytes());
    }
    ensure_not_frozen(&l)?;
    let mut text = utf8(l.data.clone(), "ノート")?;
    let at = match occurrences(&text, old).as_slice() {
        [one] => *one,
        [] => {
            return Err(AppError::config(format!(
                "--old に一致する箇所がありません: {}",
                l.target.rel
            )));
        }
        many => {
            return Err(AppError::config(format!(
                "--old が {} か所に一致します（前後の文字を足して 1 か所に絞ってください）: {}",
                many.len(),
                l.target.rel
            )));
        }
    };
    text.replace_range(at..at + old.len(), new);
    let edited = text.into_bytes();
    let was_plain = matches!(frontmatter::parse(&l.data), Parsed::Plain { .. });
    let edited = match frontmatter::parse(&edited) {
        Parsed::Broken(e) => {
            return Err(AppError::config(format!(
                "置換すると frontmatter が壊れるため中止しました: {e}"
            )));
        }
        Parsed::Plain { .. } if was_plain => edited, // L0 は L0 のまま
        Parsed::Plain { .. } => {
            return Err(AppError::config(
                "置換すると frontmatter が失われるため中止しました",
            ));
        }
        Parsed::Ok { .. } if id_of(&edited) != id_of(&l.data) => {
            return Err(AppError::config("frontmatter の id は変更できません"));
        }
        Parsed::Ok { .. } => with_keys(&edited, &[("updated", updated_value(&l.data))])?,
    };
    atomic_replace(&l.target.abs, &edited)?;
    Ok(written("note.edit", &l.target, &edited, json!({})).with_warnings(l.recovered))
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
        with_keys(&new, &[("updated", updated_value(&l.data))])?
    } else {
        new // L0 は L0 のまま（勝手に frontmatter を付けない）
    };
    atomic_replace(&l.target.abs, &new)?;
    Ok(written("note.update", &l.target, &new, json!({})).with_warnings(l.recovered))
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
        &[
            ("updated", updated_value(&l.data)),
            ("verified_at", s(today())),
        ],
    )?;
    atomic_replace(&l.target.abs, &new)?;
    Ok(written("correct", &l.target, &new, json!({})).with_warnings(l.recovered))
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
    // 入力の安い検査（タイトル・後継の既存）を日付検証より先に行い、原因を正しく報告する
    validate_title(title)?;
    // 後継は旧ノートと同じフォルダ（案件フォルダ等）に作る（`mv` と同じ規則）
    let successor_path = |t: &Target| -> AppResult<PathBuf> {
        Ok(t.abs
            .parent()
            .ok_or_else(|| AppError::runtime("親ディレクトリがありません"))?
            .join(format!("{title}.md")))
    };
    let pre = successor_path(&vault.resolve_target(spec)?)?;
    if pre.exists() {
        return Err(AppError::conflict(format!(
            "既に存在します: {}",
            vault.rel(&pre)
        )));
    }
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
    let new_path = successor_path(&l.target)?;
    let new_rel = vault.rel(&new_path);
    ensure_not_frozen(&l)?;
    let old_title = l.target.stem();
    if old_title == title {
        return Err(AppError::config("新しいタイトルが旧タイトルと同じです"));
    }
    let (kind, tags, project, old_effective) = match frontmatter::parse(&l.data) {
        Parsed::Ok { fm, .. } => (
            fm.get_str("type").unwrap_or_else(|| "note".into()),
            fm.get_list("tags"),
            fm.get_str("project").unwrap_or_default(),
            fm.get_str("effective"),
        ),
        _ => ("note".into(), Vec::new(), String::new(), None),
    };
    // 旧版の有効期間が逆転しないこと（同日の世代交代は許可。同日内の前後は
    // `supersedes`/`superseded_by` の連鎖と `created` で一意に決まる）
    if let Some(old_eff) = old_effective.as_deref()
        && let Ok(old_eff) = validate_date(old_eff.get(..10).unwrap_or(old_eff))
        && validate_date(&effective)? < old_eff
    {
        return Err(AppError::config(format!(
            "--effective {effective} は旧版の effective {old_eff} 以降の日付が必要です"
        )));
    }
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
            FmValue::List(vec![path_link(&l.target.rel, &old_title)]),
        ),
        ("project", FmValue::Str(project)),
        ("by", FmValue::Str(by)),
    ]);
    let mut body = input.to_string();
    if !body.ends_with('\n') {
        body.push('\n');
    }
    if new_path.exists() {
        return Err(AppError::conflict(format!("既に存在します: {new_rel}")));
    }
    let new_content = format!("{fm}{body}");
    let old_new = with_keys(
        &l.data,
        &[
            ("status", s("superseded")),
            ("superseded_by", s(path_link(&new_rel, title))),
            ("until", s(effective.clone())),
            ("updated", s(now)),
        ],
    )?;
    let old_rev = sha256_hex(&old_new);
    // 後継の作成と旧版の凍結を 1 つの操作記録として適用する
    let mut warnings = l.recovered.clone();
    warnings.extend(oplog::run(
        vault,
        &Op {
            kind: "supersede".into(),
            writes: vec![
                Write {
                    path: new_rel.clone(),
                    content: new_content.clone(),
                    create: true,
                    expect_rev: None,
                },
                Write {
                    path: l.target.rel.clone(),
                    content: utf8(old_new, "旧ノート")?,
                    create: false,
                    expect_rev: Some(l.rev.clone()),
                },
            ],
            removes: Vec::new(),
        },
    )?);
    let new_rev = sha256_hex(new_content.as_bytes());
    Ok(Output::new(
        "supersede",
        json!({
            "old": {"path": l.target.rel, "rev": old_rev, "status": "superseded", "until": effective},
            "new": {"id": id, "path": new_rel, "rev": new_rev, "effective": effective},
        }),
        format!("{} → {new_rel}", l.target.rel),
    )
    .with_warnings(warnings))
}

/// 世代交代の相互参照リンク：Vault 相対パス（`.md` 無し）＋表示名の題名
/// （`[[30-notes/案件/決定B|決定B]]`）。別ルート・別階層の同名と区別できる。
pub fn path_link(rel: &str, title: &str) -> String {
    let p = rel.strip_suffix(".md").unwrap_or(rel);
    format!("[[{p}|{title}]]")
}

/// 世代交代リンク（`[[path|題]]`・旧形式 `[[題]]`・素の値）を解決する。
///
/// パス形式で見つからない（`mv` 後など）場合は末尾の題名で一意に解決できるときだけ受け入れる。
pub fn resolve_link(vault: &Vault, link: &str) -> AppResult<Target> {
    let name = crate::index::link_target(link).unwrap_or_else(|| link.trim().to_string());
    match vault.resolve_target(&name) {
        Ok(t) => Ok(t),
        Err(e) if name.contains('/') => {
            let base = name.rsplit('/').next().unwrap_or(&name);
            vault.resolve_target(base).map_err(|_| e)
        }
        Err(e) => Err(e),
    }
}

/// `--restore-previous` で凍結を解く直前版（パス, 解除後の内容, 計画時の rev）。
fn previous_version(vault: &Vault, l: &Locked) -> AppResult<(String, String, String)> {
    let prev = match frontmatter::parse(&l.data) {
        Parsed::Ok { fm, .. } => fm.get_list("supersedes"),
        _ => Vec::new(),
    };
    let [prev] = prev.as_slice() else {
        return Err(AppError::config(format!(
            "{} は supersedes で直前版を 1 件だけ指していないため --restore-previous できません",
            l.target.rel
        )));
    };
    let t = resolve_link(vault, prev)?;
    if t.role != Role::Notes {
        return Err(AppError::config(format!(
            "直前版 {} は {} のノートではありません",
            t.rel,
            vault.config.folders.notes.display()
        )));
    }
    let v = vault.read_verified(&t.rel)?;
    let (status, by) = match frontmatter::parse(&v.data) {
        Parsed::Ok { fm, .. } => (fm.get_str("status"), fm.get_str("superseded_by")),
        Parsed::Plain { .. } => (None, None),
        Parsed::Broken(e) => {
            return Err(AppError::config(format!(
                "直前版 {} の frontmatter が壊れています: {e}",
                t.rel
            )));
        }
    };
    // 直前版が本ノートで世代交代されたことを相互参照で確かめる（無関係なノートを解凍しない）
    // 照合は解決済みの Vault 相対パスで行う（同名の別系列を取り違えない。旧形式の題名リンクは
    // 一意に解決できる場合のみ）
    let points_back = by
        .as_deref()
        .and_then(|b| resolve_link(vault, b).ok())
        .is_some_and(|b| b.rel == l.target.rel);
    if status.as_deref() != Some("superseded") || !points_back {
        return Err(AppError::config(format!(
            "直前版 {} は本ノートで superseded された状態ではありません（status: {}）",
            t.rel,
            status.as_deref().unwrap_or("-")
        )));
    }
    let restored = with_keys(
        &v.data,
        &[
            ("status", s("active")),
            ("superseded_by", None),
            ("until", None),
            ("updated", s(now_iso())),
        ],
    )?;
    Ok((t.rel, utf8(restored, "直前版")?, v.rev))
}

/// `brain retract`：`status: retracted`（理由を `retracted_reason` に記録）。
///
/// `restore_previous` が真なら、`supersedes` が指す直前版の凍結（`superseded`・`superseded_by`・
/// `until`）を同じ操作記録で解除し `active` に戻す（誤った世代交代の取り消し）。
pub fn retract(
    vault: &Vault,
    spec: &str,
    expected: &str,
    reason: &str,
    restore_previous: bool,
) -> AppResult<Output> {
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
    if !restore_previous {
        atomic_replace(&l.target.abs, &new)?;
        return Ok(
            written("retract", &l.target, &new, json!({"status": "retracted"}))
                .with_warnings(l.recovered),
        );
    }
    let (prev_rel, prev_content, prev_rev) = previous_version(vault, &l)?;
    let mut warnings = l.recovered.clone();
    warnings.extend(oplog::run(
        vault,
        &Op {
            kind: "retract.restore_previous".into(),
            writes: vec![
                Write {
                    path: l.target.rel.clone(),
                    content: utf8(new.clone(), "ノート")?,
                    create: false,
                    expect_rev: Some(l.rev.clone()),
                },
                Write {
                    path: prev_rel.clone(),
                    content: prev_content.clone(),
                    create: false,
                    expect_rev: Some(prev_rev),
                },
            ],
            removes: Vec::new(),
        },
    )?);
    let restored = json!({
        "path": prev_rel,
        "rev": sha256_hex(prev_content.as_bytes()),
        "status": "active",
    });
    Ok(written(
        "retract",
        &l.target,
        &new,
        json!({"status": "retracted", "restored": restored}),
    )
    .with_warnings(warnings))
}

/// `brain mv`：CAS 付きリネーム＋旧タイトルを `aliases` へ追加（他ファイル・`sources/` は書き換えない）。
///
/// 移動先の新規作成（既存なら競合）→ 移動元の削除を操作記録で適用するため、中断しても二重登録が残らない。
pub fn mv(vault: &Vault, spec: &str, expected: &str, new_title: &str) -> AppResult<Output> {
    validate_title(new_title)?;
    let l = lock_note(vault, spec)?;
    if l.rev != expected {
        return conflict(vault, "mv", &l, expected, new_title.as_bytes());
    }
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
    let rel = vault.rel(&new_path);
    if new_path.exists() {
        return Err(AppError::conflict(format!("既に存在します: {rel}")));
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
    let rev = sha256_hex(&new);
    let mut warnings = l.recovered.clone();
    warnings.extend(oplog::run(
        vault,
        &Op {
            kind: "mv".into(),
            writes: vec![Write {
                path: rel.clone(),
                content: utf8(new, "ノート")?,
                create: true,
                expect_rev: None,
            }],
            removes: vec![Remove {
                path: l.target.rel.clone(),
                rev: l.rev.clone(),
            }],
        },
    )?);
    Ok(Output::new(
        "mv",
        json!({
            "from": l.target.rel,
            "path": rel,
            "rev": rev,
            "aliases": aliases,
        }),
        format!("{} → {rel}", l.target.rel),
    )
    .with_warnings(warnings))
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
