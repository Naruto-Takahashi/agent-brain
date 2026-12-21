//! `brain lint`：Vault 全体の助言チェック（読み取り専用、L0 は無変更で許容）。

use crate::error::AppResult;
use crate::frontmatter::{Parsed, parse};
use crate::output::Output;
use crate::vault::Vault;
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::collections::HashSet;
use std::sync::OnceLock;
use walkdir::WalkDir;

pub const OVERSIZE_BYTES: u64 = 8 * 1024;

#[derive(Debug, Serialize)]
pub struct Finding {
    pub rule: &'static str,
    pub path: String,
    pub message: String,
}

pub(crate) fn link_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"!?\[\[([^\]\|#\^]*)(?:[#\^][^\]\|]*)?(?:\|[^\]]*)?\]\]").expect("valid regex")
    })
}

/// コードブロック・インラインコードを除去した本文。
pub(crate) fn strip_code(text: &str) -> String {
    let mut out = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut in_tick = false;
        for c in line.chars() {
            if c == '`' {
                in_tick = !in_tick;
            } else if !in_tick {
                out.push(c);
            }
        }
        out.push('\n');
    }
    out
}

/// テンプレート置き場（Templater の `{{...}}` や Zotero Integration の Nunjucks `{% ... %}` を含み、
/// 有効な YAML・Markdown ではない）。リンク先としては数えるが、内容の検査対象にはしない。
pub const TEMPLATES_DIR: &str = "_brain/templates/";

fn is_template(rel: &str) -> bool {
    rel.to_lowercase().starts_with(TEMPLATES_DIR)
}

fn excluded(rel: &str, vault: &Vault) -> bool {
    let local = &vault.config.folders.local;
    let first = rel.split('/').next().unwrap_or("");
    first.starts_with('.') || rel == local.as_str() || rel.starts_with(&format!("{local}/"))
}

pub fn run(vault: &Vault, strict: bool) -> AppResult<Output> {
    let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut targets: HashSet<String> = HashSet::new();
    for entry in WalkDir::new(&vault.root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let rel = vault.rel(e.path());
            rel.is_empty() || !excluded(&rel, vault)
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = vault.rel(entry.path());
        let lower = rel.to_lowercase();
        targets.insert(lower.clone());
        if let Some(stem) = lower.strip_suffix(".md") {
            targets.insert(stem.to_string());
            if let Some(name) = stem.rsplit('/').next() {
                targets.insert(name.to_string());
            }
        }
        if let Some(name) = lower.rsplit('/').next() {
            targets.insert(name.to_string());
        }
        if rel.ends_with(".md") && !is_template(&rel) {
            files.push((rel, entry.path().to_path_buf()));
        }
    }
    files.sort();

    let mut findings = Vec::new();
    let mut parsed_bodies = Vec::new();
    for (rel, path) in &files {
        let Ok(data) = std::fs::read(path) else {
            continue;
        };
        if data.len() as u64 > OVERSIZE_BYTES {
            findings.push(Finding {
                rule: "oversize",
                path: rel.clone(),
                message: format!("{}B（{}B 超）— 分割を検討", data.len(), OVERSIZE_BYTES),
            });
        }
        match parse(&data) {
            Parsed::Broken(reason) => findings.push(Finding {
                rule: "broken-frontmatter",
                path: rel.clone(),
                message: reason,
            }),
            Parsed::Ok { fm, body } => {
                for a in fm.get_list("aliases") {
                    targets.insert(a.to_lowercase());
                }
                parsed_bodies.push((rel.clone(), String::from_utf8_lossy(body).into_owned()));
            }
            Parsed::Plain { body } => {
                parsed_bodies.push((rel.clone(), String::from_utf8_lossy(body).into_owned()));
            }
        }
    }
    for (rel, body) in &parsed_bodies {
        let text = strip_code(body);
        let mut seen = HashSet::new();
        for cap in link_re().captures_iter(&text) {
            let target = cap[1].trim();
            if target.is_empty() {
                continue; // 同一ノート内見出しリンク
            }
            let key = target.trim_start_matches('/').to_lowercase();
            if targets.contains(&key) || !seen.insert(key.clone()) {
                continue;
            }
            findings.push(Finding {
                rule: "broken-link",
                path: rel.clone(),
                message: format!("リンク切れ: [[{target}]]"),
            });
        }
    }

    let mut human = String::new();
    for f in &findings {
        human.push_str(&format!("- [{}] {}: {}\n", f.rule, f.path, f.message));
    }
    human.push_str(&format!(
        "brain lint: {} ファイル検査、{} 件の助言\n",
        files.len(),
        findings.len()
    ));
    let code = u8::from(strict && !findings.is_empty());
    Ok(Output::new(
        "lint",
        json!({"files_checked": files.len(), "findings": findings}),
        human,
    )
    .with_code(code))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_regex() {
        let caps: Vec<String> = link_re()
            .captures_iter("[[a]] [[b|x]] ![[c.base]] [[d#h]] [[#local]]")
            .map(|c| c[1].to_string())
            .collect();
        assert_eq!(caps, vec!["a", "b", "c.base", "d", ""]);
    }

    #[test]
    fn templates_are_not_linted() {
        assert!(is_template("_brain/templates/paper.md"));
        assert!(is_template("_Brain/Templates/x/daily.md"));
        assert!(!is_template("_brain/templates.md"));
        assert!(!is_template("30-notes/_brain/templates/a.md"));
    }

    #[test]
    fn strip_code_removes_links_in_code() {
        let s = strip_code("x `[[a]]`\n```\n[[b]]\n```\n[[c]]");
        assert!(!s.contains("[[a]]") && !s.contains("[[b]]") && s.contains("[[c]]"));
    }
}
