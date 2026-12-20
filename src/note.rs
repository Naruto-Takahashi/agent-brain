//! `brain note new`：`notes/<title>.md` への新規作成専用（Phase 1）。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{FmValue, render};
use crate::output::Output;
use crate::vault::{Vault, now_iso, resolve_actor};
use serde_json::json;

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

pub fn run(
    vault: &Vault,
    title: &str,
    kind: &str,
    tags: &[String],
    by: Option<&str>,
    body: Option<&str>,
) -> AppResult<Output> {
    validate_title(title)?;
    if !NOTE_TYPES.contains(&kind) {
        return Err(AppError::config(format!(
            "--type は note|project|decision のいずれか: {kind}"
        )));
    }
    let by = resolve_actor(by)?;
    let tags: Vec<String> = tags
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let id = ulid::Ulid::new().to_string();
    let status = match kind {
        "project" => "active",
        _ => "",
    };
    let fm = render(&[
        ("id", FmValue::Str(id.clone())),
        ("type", FmValue::Str(kind.into())),
        ("tags", FmValue::List(tags.clone())),
        ("status", FmValue::Str(status.into())),
        ("created", FmValue::Str(now_iso())),
        ("by", FmValue::Str(by)),
    ]);
    let content = match body {
        Some(b) if !b.is_empty() => {
            let trimmed = b.trim_end_matches('\n');
            format!("{fm}\n{trimmed}\n")
        }
        _ => format!("{fm}\n"),
    };
    let path = vault.notes_dir().join(format!("{title}.md"));
    vault.create_new(&path, content.as_bytes())?;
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
