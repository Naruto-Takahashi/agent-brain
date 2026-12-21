//! `brain journal add` / `brain journal show`：ハイブリッド日誌。
//!
//! AI・CLI は `journal/events/YYYY-MM/<ulid>.md` にのみ Create-only で書き、
//! 人間日誌（`[journal] daily_path`、既定 `journal/YYYY-MM/YYYY-MM-DD.md`）には絶対に書かない。

use crate::error::AppResult;
use crate::frontmatter::{FmValue, Parsed, parse, render};
use crate::idempotency::{self, Outcome};
use crate::output::Output;
use crate::vault::{Vault, now_iso, resolve_actor, today, validate_date};
use serde_json::json;

/// frontmatter `summary` の最大文字数。
pub const SUMMARY_MAX_CHARS: usize = 80;

/// 本文の最初の非空行を空白圧縮し、最大 80 文字（UTF-8 文字単位）に切り詰める。
pub fn summary_of(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(SUMMARY_MAX_CHARS).collect()
}

pub fn add(
    vault: &Vault,
    text: &str,
    date: Option<&str>,
    by: Option<&str>,
    key: Option<&str>,
) -> AppResult<Output> {
    let by = resolve_actor(by)?;
    let date = match date {
        Some(d) => {
            validate_date(d)?;
            d.to_string()
        }
        None => today(),
    };
    let month = &date[..7];
    let dir = vault.events_dir().join(month);
    let hash = idempotency::input_hash(&["event", &date, text]);
    let created = now_iso();
    let summary = summary_of(text);
    let outcome = idempotency::create_record(vault, "event", &by, key, &hash, &dir, |id| {
        let fm = render(&[
            ("id", FmValue::Str(id.into())),
            ("type", FmValue::Str("event".into())),
            ("date", FmValue::Str(date.clone())),
            ("created", FmValue::Str(created.clone())),
            ("by", FmValue::Str(by.clone())),
            ("summary", FmValue::Str(summary.clone())),
        ]);
        format!("{fm}\n{text}\n")
    })?;
    let (rec, replayed) = match outcome {
        Outcome::Created(r) => (r, false),
        Outcome::Replayed(r) => (r, true),
    };
    let human = if replayed {
        format!("{} (既存・冪等再送)", rec.path)
    } else {
        rec.path.clone()
    };
    Ok(Output::new(
        "journal.add",
        json!({"id": rec.id, "path": rec.path, "date": date, "replayed": replayed}),
        human,
    ))
}

#[derive(Debug, Clone)]
pub struct Event {
    pub id: String,
    pub created: String,
    pub by: String,
    pub date: String,
    pub body: String,
    pub path: String,
}

/// 月ディレクトリ内のイベントを読む（壊れたものは無視）。
pub fn read_events_in_month(vault: &Vault, month: &str) -> Vec<Event> {
    let dir = vault.events_dir().join(month);
    let mut out = Vec::new();
    for entry in vault.list_dir(&dir) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if let Some(ev) = read_event(vault, &path) {
            out.push(ev);
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

pub fn read_event(vault: &Vault, path: &std::path::Path) -> Option<Event> {
    let data = vault.read_file(path)?;
    let Parsed::Ok { fm, body } = parse(&data) else {
        return None;
    };
    if fm.get_str("type").as_deref() != Some("event") {
        return None;
    }
    let id = fm.get_str("id").unwrap_or_else(|| {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    Some(Event {
        id,
        created: fm.get_str("created").unwrap_or_default(),
        by: fm.get_str("by").unwrap_or_default(),
        date: fm.get_str("date").unwrap_or_default(),
        body: String::from_utf8_lossy(body).trim().to_string(),
        path: vault.rel(path),
    })
}

pub fn show(vault: &Vault, date: Option<&str>) -> AppResult<Output> {
    let date = match date {
        Some(d) => {
            validate_date(d)?;
            d.to_string()
        }
        None => today(),
    };
    let month = &date[..7];
    let human_path = vault
        .journal_dir()
        .join(vault.config.journal.daily_rel(&date));
    // 展開後の実パスが人間日誌の役割に収まることを確かめる（隔離領域・イベント領域は読まない）
    let human_rel = vault.rel(&human_path);
    let role = vault.role_of(&human_rel);
    if role != crate::vault::Role::Journal {
        return Err(crate::error::AppError::config(format!(
            "journal.daily_path の展開先 {human_rel} は人間日誌の領域ではありません（{}）",
            role.label()
        )));
    }
    let human_content = vault
        .read_file(&human_path)
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let mut events: Vec<Event> = read_events_in_month(vault, month)
        .into_iter()
        .filter(|e| e.date == date)
        .collect();
    events.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));

    let mut human = format!("# {date}\n");
    match &human_content {
        Some(c) => {
            human.push_str(&format!("\n## 人間日誌 ({})\n\n", vault.rel(&human_path)));
            human.push_str(c.trim_end());
            human.push('\n');
        }
        None => human.push_str("\n## 人間日誌\n\n(なし)\n"),
    }
    human.push_str(&format!("\n## イベント ({} 件)\n\n", events.len()));
    for e in &events {
        let time = e.created.get(11..16).unwrap_or("--:--");
        let first = e.body.lines().next().unwrap_or("");
        human.push_str(&format!("- {time} [{}] {first}\n", e.by));
        for extra in e.body.lines().skip(1) {
            human.push_str(&format!("  {extra}\n"));
        }
    }
    let data = json!({
        "date": date,
        "human_journal": human_content.as_ref().map(|c| json!({
            "path": vault.rel(&human_path),
            "content": c,
        })),
        "events": events.iter().map(|e| json!({
            "id": e.id, "created": e.created, "by": e.by, "path": e.path, "body": e.body,
        })).collect::<Vec<_>>(),
    });
    Ok(Output::new("journal.show", data, human))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_is_first_line_collapsed_and_char_bounded() {
        assert_eq!(summary_of("\n\n  a   b\tc  \nsecond"), "a b c");
        let long = "あ".repeat(100);
        let s = summary_of(&long);
        assert_eq!(s.chars().count(), SUMMARY_MAX_CHARS);
        assert_eq!(summary_of("   \n"), "");
    }
}
