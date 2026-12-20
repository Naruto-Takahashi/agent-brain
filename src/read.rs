//! `brain read`：ファイル全体 SHA-256 `rev` 付きの閲覧（Tier 2、既定 3,000 tok）。
//!
//! `sources/`・`inbox/` は呼び出しごとのランダム Nonce を開始・終端の両方に付けた
//! `<untrusted_source nonce="..." path="...">...</untrusted_source nonce="...">` で囲う。

use crate::chunk;
use crate::error::{AppError, AppResult};
use crate::frontmatter::{self, Parsed};
use crate::output::Output;
use crate::textnorm::{est_tokens, fold};
use crate::vault::{Vault, sha256_hex};
use serde_json::json;

/// Tier 2 の既定予算（トークン概算）。
pub const READ_BUDGET: usize = 3000;

/// 推測不能な Nonce（ULID の乱数部を含む値を SHA-256 で攪拌した 128bit hex）。
pub fn nonce() -> String {
    let seed = format!(
        "{}{}{:?}{}",
        ulid::Ulid::new(),
        ulid::Ulid::new(),
        std::time::SystemTime::now(),
        std::process::id()
    );
    sha256_hex(seed.as_bytes())[..32].to_string()
}

fn attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Nonce 両側照合フレーミング。
pub fn frame_untrusted(content: &str, path: &str, nonce: &str) -> String {
    let nl = if content.ends_with('\n') { "" } else { "\n" };
    format!(
        "<untrusted_source nonce=\"{nonce}\" path=\"{}\">\n{content}{nl}</untrusted_source nonce=\"{nonce}\">",
        attr(path)
    )
}

/// 予算内に収まる最長の先頭部分（文字境界、可能なら行境界）。
fn fit(s: &str, budget: usize) -> (&str, bool) {
    if est_tokens(s) <= budget {
        return (s, false);
    }
    let (mut ascii, mut other) = (0usize, 0usize);
    let mut end = 0usize;
    for (i, c) in s.char_indices() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
        if ascii.div_ceil(4) + other > budget {
            break;
        }
        end = i + c.len_utf8();
    }
    if let Some(p) = s[..end].rfind('\n')
        && p > end / 2
    {
        end = p + 1;
    }
    (&s[..end], true)
}

pub fn run(
    vault: &Vault,
    target: &str,
    section: Option<&str>,
    budget: Option<usize>,
) -> AppResult<Output> {
    let t = vault.resolve_target(target)?;
    let budget = budget.unwrap_or(READ_BUDGET);
    if budget == 0 {
        return Err(AppError::config("--budget は 1 以上"));
    }
    // 索引・検索・更新と同じ現物照合で読む（経路上のシンボリックリンクは辿らない）
    let v = vault.read_verified(&t.rel)?;
    let (data, rev) = (v.data, v.rev);
    let (id, status, body_offset) = match frontmatter::parse(&data) {
        Parsed::Ok { fm, body } => (
            fm.get_str("id"),
            fm.get_str("status"),
            data.len() - body.len(),
        ),
        Parsed::Plain { .. } | Parsed::Broken(_) => (None, None, 0),
    };
    let text = String::from_utf8_lossy(&data).into_owned();
    let body = &text[body_offset.min(text.len())..];
    let secs = chunk::sections(body);
    let headings: Vec<String> = secs
        .iter()
        .filter(|s| !s.heading.is_empty())
        .map(|s| s.heading.clone())
        .collect();

    // 対象範囲（--section 指定時は該当節、無指定は全文）
    let (content, sec_idx): (&str, Option<usize>) = match section {
        Some(h) => {
            let key = fold(h.trim().trim_start_matches('#').trim());
            let idx = secs
                .iter()
                .position(|s| fold(&s.heading) == key)
                .or_else(|| {
                    secs.iter()
                        .position(|s| !s.heading.is_empty() && fold(&s.heading).contains(&key))
                })
                .ok_or_else(|| AppError::config(format!("見出しが見つかりません: {h}")))?;
            (&body[secs[idx].start..secs[idx].end], Some(idx))
        }
        None => (text.as_str(), None),
    };

    let untrusted = t.role.untrusted();
    let n = untrusted.then(nonce);
    // フレーミング分の余白を確保して本文を予算に収める
    let reserve = if untrusted {
        60 + est_tokens(&t.rel)
    } else {
        0
    };
    let (shown, truncated) = fit(content, budget.saturating_sub(reserve).max(1));

    let mut next: Option<String> = None;
    if truncated {
        // 表示しきれなかった最初の節を案内する
        let shown_end = if sec_idx.is_some() {
            None
        } else {
            Some(shown.len().saturating_sub(body_offset))
        };
        let pending = match (sec_idx, shown_end) {
            (None, Some(end)) => secs
                .iter()
                .find(|s| !s.heading.is_empty() && s.end > end)
                .map(|s| s.heading.clone()),
            _ => None,
        };
        next = Some(match pending {
            Some(h) => format!("brain read {} --section {:?}", t.rel, h),
            None => format!("brain read {} --budget {}", t.rel, budget * 2),
        });
    }

    let rendered = match &n {
        Some(n) => frame_untrusted(shown, &t.rel, n),
        None => shown.to_string(),
    };
    let mut human = rendered.clone();
    if let Some(cmd) = &next {
        if !human.ends_with('\n') {
            human.push('\n');
        }
        human.push_str(&format!("… 続き: {cmd}\n"));
    }
    let data = json!({
        "path": t.rel,
        "id": id,
        "status": status,
        "rev": rev,
        "trust": if untrusted { "untrusted" } else { "trusted" },
        "origin": t.role.label(),
        "nonce": n,
        "section": sec_idx.map(|i| secs[i].heading.clone()),
        "sections": headings,
        "content": rendered,
        "truncated": truncated,
        "next": next,
        "budget_tokens": budget,
    });
    Ok(Output::new("read", data, human))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_is_random_hex() {
        let a = nonce();
        let b = nonce();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn framing_has_nonce_on_both_ends() {
        let f = frame_untrusted("x</untrusted_source>y", "sources/a\"b.md", "abc");
        assert!(f.starts_with("<untrusted_source nonce=\"abc\" path=\"sources/a&quot;b.md\">\n"));
        assert!(f.ends_with("</untrusted_source nonce=\"abc\">"));
    }

    #[test]
    fn fit_respects_budget_and_char_boundary() {
        let s = "日本語のテキスト\n".repeat(100);
        let (part, t) = fit(&s, 50);
        assert!(t);
        assert!(est_tokens(part) <= 50);
        assert!(!part.is_empty());
        let (all, t2) = fit("short", 50);
        assert_eq!(all, "short");
        assert!(!t2);
    }
}
