//! Markdown 本文の見出し節分割（`pulldown-cmark` AST、H1〜H3）。
//!
//! 呼び出し側は frontmatter を除いた本文を渡すこと（YAML 終端の `---` が setext 見出しに化けるため）。

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};

/// 長節を段落境界で分割する目安（文字数）。
pub const SECTION_MAX_CHARS: usize = 4000;

/// 見出し節。オフセットは本文内のバイト位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// 見出しレベル（前文は 0）。
    pub level: u8,
    /// 見出しテキスト（前文は空）。
    pub heading: String,
    /// 節の開始（見出し行の先頭）。
    pub start: usize,
    /// 見出し行の直後（節本文の開始）。
    pub content_start: usize,
    /// 節の終端（次の H1〜H3 の開始、または本文末尾）。
    pub end: usize,
}

fn level_num(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// H1〜H3 で節に分割する（コードフェンス内の `#` は AST 上見出しにならない）。
pub fn sections(body: &str) -> Vec<Section> {
    let mut heads: Vec<(u8, String, usize, usize)> = Vec::new();
    let mut cur: Option<(u8, String, usize, usize)> = None;
    for (ev, range) in Parser::new(body).into_offset_iter() {
        match ev {
            Event::Start(Tag::Heading { level, .. }) if level_num(level) <= 3 => {
                cur = Some((level_num(level), String::new(), range.start, range.end));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(h) = cur.take() {
                    heads.push(h);
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if let Some(h) = cur.as_mut() {
                    h.1.push_str(&t);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    let first = heads.first().map_or(body.len(), |h| h.2);
    if !body[..first].trim().is_empty() {
        out.push(Section {
            level: 0,
            heading: String::new(),
            start: 0,
            content_start: 0,
            end: first,
        });
    }
    for (i, (level, heading, start, hend)) in heads.iter().enumerate() {
        let end = heads.get(i + 1).map_or(body.len(), |n| n.2);
        // 見出し行の改行までを見出しとして扱う
        let content_start = if body[..*hend].ends_with('\n') {
            *hend
        } else {
            body[*hend..end]
                .find('\n')
                .map_or(end, |p| (*hend + p + 1).min(end))
        };
        out.push(Section {
            level: *level,
            heading: heading.trim().to_string(),
            start: *start,
            content_start,
            end,
        });
    }
    out
}

/// 長い節を段落境界（空行）で `max` 文字程度に分割する（連結すると原文に戻る）。
pub fn split_long(text: &str, max: usize) -> Vec<&str> {
    let max = max.max(1);
    if text.chars().count() <= max {
        return vec![text];
    }
    // 段落（末尾の空行を含む）単位の境界
    let mut bounds: Vec<usize> = text.match_indices("\n\n").map(|(i, _)| i + 2).collect();
    bounds.push(text.len());
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev = 0usize;
    for b in bounds {
        if b <= prev {
            continue;
        }
        if text[start..b].chars().count() > max && prev > start {
            out.push(&text[start..prev]);
            start = prev;
        }
        // 1 段落だけで上限超過なら文字境界で強制分割
        while text[start..b].chars().count() > max {
            let cut = text[start..]
                .char_indices()
                .nth(max)
                .map_or(b, |(i, _)| start + i);
            out.push(&text[start..cut]);
            start = cut;
        }
        prev = b;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_h1_to_h3_and_ignores_code_fence() {
        let body = "前文です\n\n# 設計\n本文A\n```\n# not heading\n```\n## 詳細 `code`\n本文B\n#### 深い\nC\n### 末尾\nD\n";
        let s = sections(body);
        let heads: Vec<_> = s.iter().map(|x| (x.level, x.heading.as_str())).collect();
        assert_eq!(
            heads,
            vec![(0, ""), (1, "設計"), (2, "詳細 code"), (3, "末尾")]
        );
        assert!(body[s[1].content_start..s[1].end].contains("# not heading"));
        assert!(body[s[2].content_start..s[2].end].contains("#### 深い"));
        assert_eq!(&body[s[3].content_start..s[3].end], "D\n");
    }

    #[test]
    fn no_headings_is_single_preamble() {
        let s = sections("ただのメモ\n");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].level, 0);
        assert!(sections("").is_empty());
    }

    #[test]
    fn long_sections_split_on_paragraphs() {
        let para = "あ".repeat(30);
        let text = [para.as_str(); 10].join("\n\n");
        let parts = split_long(&text, 100);
        assert!(parts.len() > 1);
        assert_eq!(parts.concat(), text);
        for p in &parts {
            assert!(p.chars().count() <= 100, "{}", p.chars().count());
        }
    }
}
