//! `brain eval`：`golden.jsonl` による最小評価（`recall@5`・`forbid-leak`・`p95`）。
//!
//! 1 行 1 ケース：`{"query": "..."}` または `{"queries": [...]}`、
//! `"expect": [<path|title|id>...]`、`"forbid": [...]`、任意で `"scope": "all"`・`"as_of"`。
//! `forbid-leak` は禁止指定に加え、`local/` や現物 `status: retracted` の混入も数える（> 0 で終了コード 1）。

use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, Parsed};
use crate::output::Output;
use crate::search::{self, FIND_BUDGET, MAX_CARDS, Opts};
use crate::vault::{Role, Vault, validate_date};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const DEFAULT_GOLDEN: &str = "_brain/eval/golden.jsonl";
const K: usize = 5;

#[derive(Debug, Deserialize)]
struct Case {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    queries: Vec<String>,
    #[serde(default)]
    expect: Vec<String>,
    #[serde(default)]
    forbid: Vec<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    as_of: Option<String>,
}

/// 結果パスが指定（パス・`.md` 無しパス・タイトル・ID）に一致するか。
fn matches(spec: &str, path: &str, title: &str, id: Option<&str>) -> bool {
    let spec = spec.trim();
    spec == path
        || format!("{spec}.md") == path
        || spec == title
        || id == Some(spec)
        || path.rsplit('/').next() == Some(spec)
}

/// 出力に現れた参照のタイトル・ID と、状態による漏洩理由（`local/` 等の禁止領域・現物 `retracted`）。
fn describe(vault: &Vault, path: &str) -> (String, Option<String>, Option<String>) {
    let title = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if vault.role_of(path) == Role::Forbidden {
        return (title, None, Some(format!("{path}: 禁止領域")));
    }
    let data = std::fs::read(vault.root.join(path)).unwrap_or_default();
    let (id, status) = match frontmatter::parse(&data) {
        Parsed::Ok { fm, .. } => (fm.get_str("id"), fm.get_str("status")),
        _ => (None, None),
    };
    let id = id.or_else(|| crate::vault::looks_like_ulid(&title).then(|| title.clone()));
    let leak = (status.as_deref() == Some("retracted")).then(|| format!("{path}: retracted"));
    (title, id, leak)
}

fn p95(samples: &mut [f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((samples.len() as f64) * 0.95).ceil() as usize;
    samples[idx.clamp(1, samples.len()) - 1]
}

pub fn run(vault: &Vault, file: Option<&Path>) -> AppResult<Output> {
    let path: PathBuf = file.map_or_else(|| vault.path(DEFAULT_GOLDEN), Path::to_path_buf);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| AppError::config(format!("{} を読めません: {e}", path.display())))?;
    let mut recall_sum = 0.0;
    let mut recall_n = 0usize;
    let mut leaks = 0usize;
    let mut lat = Vec::new();
    let mut cases_out = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let case: Case = serde_json::from_str(line).map_err(|e| {
            AppError::config(format!(
                "{}:{}: JSON が不正です: {e}",
                path.display(),
                lineno + 1
            ))
        })?;
        let mut queries = case.queries.clone();
        if let Some(q) = &case.query {
            queries.insert(0, q.clone());
        }
        if queries.is_empty() {
            return Err(AppError::config(format!(
                "{}:{}: query がありません",
                path.display(),
                lineno + 1
            )));
        }
        let as_of = match &case.as_of {
            Some(d) => validate_date(d)?,
            None => chrono::Local::now().date_naive(),
        };
        let opts = Opts {
            queries: queries.clone(),
            scope_all: case.scope.as_deref() == Some("all"),
            as_of,
            limit: MAX_CARDS,
            budget: FIND_BUDGET,
        };
        let t0 = Instant::now();
        let o = search::search(vault, &opts)?;
        lat.push(t0.elapsed().as_secs_f64() * 1000.0);

        let top: Vec<&search::Card> = o.cards.iter().take(K).collect();
        let mut missing = Vec::new();
        if !case.expect.is_empty() {
            let mut hit = 0usize;
            for e in &case.expect {
                if top
                    .iter()
                    .any(|c| matches(e, &c.path, &c.title, c.id.as_deref()))
                {
                    hit += 1;
                } else {
                    missing.push(e.clone());
                }
            }
            recall_sum += hit as f64 / case.expect.len() as f64;
            recall_n += 1;
        }
        let mut leaked = Vec::new();
        // find が公開する全参照（カード・replaced_from・related・ambiguities）をパス・タイトル・ID で照合
        for p in o.referenced_paths() {
            let (title, id, state_leak) = describe(vault, &p);
            if case
                .forbid
                .iter()
                .any(|f| matches(f, &p, &title, id.as_deref()))
            {
                leaked.push(format!("{p}: forbid 指定"));
            } else if let Some(why) = state_leak {
                leaked.push(why);
            }
        }
        leaks += leaked.len();
        cases_out.push(json!({
            "queries": queries,
            "top": top.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
            "missing": missing,
            "leaked": leaked,
            "relaxation": o.level.label(),
        }));
    }
    if cases_out.is_empty() {
        return Err(AppError::config(format!(
            "{} にケースがありません",
            path.display()
        )));
    }
    let recall = if recall_n == 0 {
        1.0
    } else {
        recall_sum / recall_n as f64
    };
    let p95_ms = p95(&mut lat);
    let code = u8::from(leaks > 0);
    let human = format!(
        "cases: {}\nrecall@5: {recall:.3}\nforbid-leak: {leaks}\np95: {p95_ms:.1} ms",
        cases_out.len()
    );
    Ok(Output::new(
        "eval",
        json!({
            "file": path.to_string_lossy(),
            "cases": cases_out.len(),
            "recall_at_5": (recall * 1000.0).round() / 1000.0,
            "forbid_leak": leaks,
            "p95_ms": (p95_ms * 10.0).round() / 10.0,
            "details": cases_out,
        }),
        human,
    )
    .with_code(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_matching() {
        assert!(matches("notes/a.md", "notes/a.md", "a", None));
        assert!(matches("notes/a", "notes/a.md", "a", None));
        assert!(matches("a", "notes/a.md", "a", None));
        assert!(matches("01J", "notes/a.md", "a", Some("01J")));
        assert!(!matches("b", "notes/a.md", "a", None));
    }

    #[test]
    fn p95_nearest_rank() {
        let mut v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(p95(&mut v), 19.0);
        assert_eq!(p95(&mut [5.0]), 5.0);
        assert_eq!(p95(&mut []), 0.0);
    }
}
