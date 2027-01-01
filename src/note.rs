//! `brain note new`：`notes/[<dir>/]<title>.md` への新規作成専用。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, FmValue, Frontmatter, Parsed, render, set_keys};
use crate::output::Output;
use crate::vault::{Role, Vault, now_iso, resolve_actor};
use serde_json::json;
use std::path::PathBuf;

pub const NOTE_TYPES: [&str; 3] = ["note", "project", "decision"];

pub fn validate_title(title: &str) -> AppResult<()> {
    let bad_char = title.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '#' | '^' | '[' | ']'
            )
    });
    if title.trim().is_empty()
        || title != title.trim()
        || title.starts_with('.')
        || bad_char
        || title.len() > 200
    {
        return Err(AppError::config(format!(
            "タイトルが不正です: {title:?}（空・先頭ドット・/ \\ : * ? \" < > | # ^ [ ] は使用不可）"
        )));
    }
    Ok(())
}

/// `--dir` を作成先ディレクトリへ解決する（notes 配下のみ）。
///
/// `30-notes/案件` のような Vault 相対と、notes の先頭要素からの相対（`案件`）の両方を受け付ける。
fn resolve_dir(vault: &Vault, dir: &str) -> AppResult<PathBuf> {
    let d = dir.trim_end_matches('/');
    for seg in d.split('/') {
        validate_title(seg).map_err(|_| {
            AppError::config(format!(
                "--dir が不正です: {dir:?}（notes 配下の相対パスで指定）"
            ))
        })?;
    }
    let path = if vault.role_of(d) == Role::Notes {
        vault.path(d)
    } else {
        vault.notes_dir().join(d)
    };
    if vault.role_of(&vault.rel(&path)) != Role::Notes {
        return Err(AppError::config(format!(
            "--dir は {} 配下に限ります: {dir:?}",
            vault.config.folders.notes.display()
        )));
    }
    Ok(path)
}

pub fn run(
    vault: &Vault,
    title: &str,
    dir: Option<&str>,
    kind: Option<&str>,
    tags: &[String],
    by: Option<&str>,
    body: Option<&str>,
) -> AppResult<Output> {
    validate_title(title)?;
    let dir = match dir {
        Some(d) => resolve_dir(vault, d)?,
        None => vault.notes_dir(),
    };
    let body = body.unwrap_or_default();
    let has_fm = body.starts_with("---\n") || body.starts_with("---\r\n");
    let given = match frontmatter::parse(body.as_bytes()) {
        Parsed::Ok { fm, .. } if has_fm => fm,
        Parsed::Broken(e) if has_fm => {
            return Err(AppError::config(format!(
                "--body の frontmatter が壊れています: {e}"
            )));
        }
        _ => Frontmatter::default(),
    };
    let has = |key: &str| given.map.contains_key(key);
    if has("id") {
        return Err(AppError::config(
            "--body の frontmatter に id は指定できません（自動採番します）",
        ));
    }
    for (key, flag) in [("type", kind.is_some()), ("tags", !tags.is_empty())] {
        if flag && has(key) {
            return Err(AppError::config(format!(
                "{key} が --{key} と --body の frontmatter の両方にあります（片方だけにしてください）"
            )));
        }
    }
    let kind = match kind {
        Some(k) => k.to_string(),
        None if has("type") => given.get_str("type").unwrap_or_default(),
        None => "note".into(),
    };
    if !NOTE_TYPES.contains(&kind.as_str()) {
        return Err(AppError::config(format!(
            "--type は note|project|decision のいずれか: {kind}"
        )));
    }
    let by = resolve_actor(by)?;
    let tags: Vec<String> = if has("tags") {
        given.get_list("tags")
    } else {
        tags.iter()
            .map(|t| t.trim().trim_start_matches('#').to_string())
            .filter(|t| !t.is_empty())
            .collect()
    };
    let id = ulid::Ulid::new().to_string();
    let status = match kind.as_str() {
        "project" => "active",
        _ => "",
    };
    let fields = [
        ("id", FmValue::Str(id.clone())),
        ("type", FmValue::Str(kind.clone())),
        ("tags", FmValue::List(tags.clone())),
        ("status", FmValue::Str(status.into())),
        ("created", FmValue::Str(now_iso())),
        ("by", FmValue::Str(by)),
    ];
    let content = if has_fm {
        // 渡された frontmatter は順序・未知のキーごと保ち、来歴（created・by）と不足分だけを書く
        let updates: Vec<(&str, Option<FmValue>)> = fields
            .into_iter()
            .filter(|(k, _)| matches!(*k, "created" | "by") || !has(k))
            .map(|(k, v)| (k, Some(v)))
            .collect();
        let mut data = set_keys(body.as_bytes(), &updates)
            .map_err(|e| AppError::config(format!("frontmatter を作成できません: {e}")))?;
        if !data.ends_with(b"\n") {
            data.push(b'\n');
        }
        data
    } else {
        let fm = render(&fields);
        let text = match body.trim_end_matches('\n') {
            "" => format!("{fm}\n"),
            b => format!("{fm}\n{b}\n"),
        };
        text.into_bytes()
    };
    let path = dir.join(format!("{title}.md"));
    vault.create_new(&path, &content)?;
    let rel = vault.rel(&path);
    Ok(Output::new(
        "note.new",
        json!({"id": id, "path": rel, "type": kind, "tags": tags}),
        rel.clone(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert!(validate_title("Rust メモ").is_ok());
        assert!(validate_title("../x").is_err());
        assert!(validate_title("a/b").is_err());
        assert!(validate_title("").is_err());
        assert!(validate_title(".hidden").is_err());
        assert!(validate_title("a[b]").is_err());
    }
}
