//! `brain brief`：固定予算（上限 4096B、目標 3072B）厳守の起動文脈。

use crate::config::{BRIEF_HARD_MAX, BRIEF_TARGET};
use crate::error::{AppError, AppResult};
use crate::frontmatter::{Parsed, parse};
use crate::output::Output;
use crate::vault::Vault;
use serde_json::json;

const MAX_PROJECTS: usize = 10;
const MAX_EVENTS: usize = 8;
const LINE_MAX: usize = 160;

pub const RECALL_PROTOCOL: &str = "## 想起プロトコル\n\
1. 作業前にこの brief で案件・未処理・直近の流れを確認する\n\
2. 検索は `brain find \"<語>\"`（旧決定は最新へ自動案内）、詳細は `brain read \"<target>\"` で読む\n\
3. 訂正されたとき・失敗に気づいたときは、別の作業にも当てはまる教訓をその場で `brain note new \"<状況と教訓>\" --tags mistake,<主題> --by agent:<name> --body` に 1 件残す\n\
4. 思いつきは `brain capture`、知識・決定は `brain note new --body`、他に残らない出来事だけ `brain journal add` で残す\n\
5. 人間日誌・00-inbox/・10-journal/events/・20-sources/ の既存ファイルは書き換えない\n";

/// UTF-8 境界を保って `max` バイト以内に切り詰める。
pub fn truncate_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn one_line(s: &str) -> String {
    let l = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let t = truncate_bytes(l, LINE_MAX);
    if t.len() < l.len() {
        format!("{t}…")
    } else {
        t.to_string()
    }
}

fn active_projects(vault: &Vault) -> Vec<String> {
    let mut out = Vec::new();
    for p in vault.notes_md_files() {
        let Some(data) = vault.read_file(&p) else {
            continue;
        };
        if let Parsed::Ok { fm, .. } = parse(&data)
            && fm.get_str("type").as_deref() == Some("project")
            && fm.get_str("status").as_deref().unwrap_or("active") == "active"
            && let Some(stem) = p.file_stem()
        {
            out.push(stem.to_string_lossy().into_owned());
        }
    }
    out.sort();
    out
}

fn inbox_count(vault: &Vault) -> usize {
    crate::reflect::inbox_files(vault).len()
}

/// 直近イベント（新しい月から ULID 降順に最大 n 件）。
fn recent_events(vault: &Vault, n: usize) -> Vec<crate::journal::Event> {
    let mut months: Vec<String> = vault
        .list_dir(&vault.events_dir())
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    months.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = Vec::new();
    for m in months {
        let mut evs = crate::journal::read_events_in_month(vault, &m);
        evs.reverse();
        for e in evs {
            out.push(e);
            if out.len() >= n {
                return out;
            }
        }
    }
    out
}

/// 優先順位付きのセクション行から予算内の本文を組み立てる。
pub fn assemble(sections: &[Vec<String>], budget: usize) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    'outer: for sec in sections {
        for line in sec {
            let need = line.len() + 1;
            if out.len() + need > budget {
                truncated = true;
                break 'outer;
            }
            out.push_str(line);
            out.push('\n');
        }
    }
    let out = truncate_bytes(&out, budget).to_string();
    (out, truncated)
}

pub fn run(vault: &Vault, budget: Option<usize>, as_json: bool) -> AppResult<Output> {
    let requested = budget.unwrap_or(vault.config.brief.budget);
    if requested == 0 {
        return Err(AppError::config("--budget は 1 以上"));
    }
    let budget = requested.min(BRIEF_HARD_MAX);

    let projects = active_projects(vault);
    let inbox = inbox_count(vault);
    let events = recent_events(vault, MAX_EVENTS);

    let header = vec![format!(
        "# brain brief（予算 {budget}B / 目標 {BRIEF_TARGET}B）"
    )];
    let mut status = vec![String::new(), "## 状態".to_string()];
    status.push(format!("- inbox 未処理: {inbox} 件"));
    status.push(format!("- 進行中案件: {} 件", projects.len()));

    let mut proj = vec![
        String::new(),
        "## 進行中の案件 (type: project, status: active)".to_string(),
    ];
    if projects.is_empty() {
        proj.push("- (なし)".into());
    }
    for p in projects.iter().take(MAX_PROJECTS) {
        proj.push(format!("- [[{}]]", one_line(p)));
    }
    if projects.len() > MAX_PROJECTS {
        proj.push(format!("- …ほか {} 件", projects.len() - MAX_PROJECTS));
    }

    let mut evs = vec![String::new(), "## 直近のイベント".to_string()];
    if events.is_empty() {
        evs.push("- (なし)".into());
    }
    for e in &events {
        evs.push(format!("- {} [{}] {}", e.date, e.by, one_line(&e.body)));
    }

    let protocol: Vec<String> = std::iter::once(String::new())
        .chain(
            crate::init::render_template(RECALL_PROTOCOL, &vault.config)
                .lines()
                .map(str::to_string)
                .collect::<Vec<_>>(),
        )
        .collect();
    let (signals, signal_source) = crate::reflect::brief_signals(vault);
    let signals: Vec<crate::reflect::Signal> = signals
        .into_iter()
        .filter(|s| s.paths.len() >= crate::reflect::SIGNAL_MIN)
        .collect();
    let mut maint = vec![String::new(), "## メンテナンス待ち".to_string()];
    if inbox > 0 {
        maint.push(format!(
            "- {}/ に {inbox} 件の未処理 → `brain reflect --prepare` で整理",
            vault.config.folders.inbox
        ));
    }
    if let Some(top) = signals.first() {
        maint.push(format!(
            "- 反復シグナル {} 組（最多: {} ×{}）→ `brain reflect --prepare` でスキル化・チェック卒業を検討",
            signals.len(),
            one_line(&top.key),
            top.paths.len()
        ));
    }
    if maint.len() == 2 {
        maint.push("- なし".into());
    }

    // 優先順：見出し → 状態 → 想起プロトコル → メンテ → 案件 → イベント
    let sections = [header, status, protocol, maint, proj, evs];
    let build = |text_budget: usize| {
        let (text, truncated) = assemble(&sections, text_budget);
        Output::new(
            "brief",
            json!({
                "budget": budget,
                "bytes": text.len(),
                "truncated": truncated,
                "inbox_count": inbox,
                "active_project_count": projects.len(),
                "signal_count": signals.len(),
                "signal_source": signal_source.label(),
                "text": text,
            }),
            text,
        )
    };
    if !as_json {
        return Ok(build(budget));
    }
    // JSON モードは stdout 全体（封筒＋改行）を予算内に収める。
    // 本文が空でも封筒が収まらない予算は、予算超過の成功出力を返さずエラーにする。
    let min = build(0).json_string().len() + 1;
    if min > budget {
        return Err(AppError::config(format!(
            "--budget {budget} では JSON 出力が収まりません（最小 {min}B）"
        )));
    }
    let mut text_budget = budget;
    loop {
        let out = build(text_budget);
        let total = out.json_string().len() + 1;
        if total <= budget || text_budget == 0 {
            return Ok(out);
        }
        text_budget = text_budget.saturating_sub(total - budget);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_respects_char_boundary() {
        let s = "あいう"; // 9 bytes
        assert_eq!(truncate_bytes(s, 4), "あ");
        assert_eq!(truncate_bytes(s, 9), s);
    }

    #[test]
    fn assemble_never_exceeds_budget() {
        let big: Vec<String> = (0..500).map(|i| format!("- 行 {i} あいうえお")).collect();
        for budget in [1, 10, 100, 3072, 4096] {
            let (t, trunc) = assemble(&[vec!["# h".into()], big.clone()], budget);
            assert!(t.len() <= budget);
            assert!(trunc);
        }
    }
}
