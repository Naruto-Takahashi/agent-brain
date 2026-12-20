//! 索引・クエリ共通の正規化（純関数）。
//!
//! - NFKC 正規化 ＋ `camelCase` / `snake_case` 分割後に小文字化。
//! - 和文（CJK 連続ラン）：索引側は 2-gram 空白区切り＋終端ユニグラム、
//!   クエリ側は 2 文字以上なら bigram 列フレーズ（終端ユニグラム無し）、1 文字は前方一致。
//! - 英語・識別子：語全体＋分割パーツの Dual Emission。

use unicode_normalization::UnicodeNormalization;

/// CJK 連続ランを構成する文字か（漢字・ひらがな・カタカナ・ハングル・長音・々 等）。
///
/// ブロック範囲に加えて文字種（英数字＝Unicode の L*/N*）で絞り込み、中点「・」や
/// 濁点「゛」等の記号・句読点をランに含めない。長音「ー」・反復記号「々ゝゞヽヾ」・「〇」は
/// 文字種上 L*/N* のため含まれ、FTS5 `unicode61` のトークン境界とも一致する。
pub fn is_cjk(c: char) -> bool {
    let in_block = matches!(c as u32,
        0x3005..=0x3007          // 々 〆 〇
        | 0x3041..=0x309F        // ひらがな
        | 0x30A0..=0x30FF        // カタカナ（長音 ー を含む）
        | 0x31F0..=0x31FF        // カタカナ拡張
        | 0x3400..=0x4DBF        // CJK 拡張 A
        | 0x4E00..=0x9FFF        // CJK 統合漢字
        | 0xAC00..=0xD7AF        // ハングル音節
        | 0xF900..=0xFAFF        // CJK 互換漢字
        | 0x20000..=0x3FFFF      // CJK 拡張 B 以降
    );
    in_block && c.is_alphanumeric()
}

fn is_word_char(c: char) -> bool {
    !is_cjk(c) && (c.is_alphanumeric() || c == '_')
}

/// NFKC 正規化のみ（大文字小文字は保持）。
pub fn nfkc(s: &str) -> String {
    s.nfkc().collect()
}

/// 比較用の畳み込み（NFKC ＋ 小文字化）。
pub fn fold(s: &str) -> String {
    nfkc(s).to_lowercase()
}

/// 正規化済みテキストの区分。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Cjk(Vec<char>),
    Word(String),
}

fn segments(s: &str) -> Vec<Seg> {
    let norm = nfkc(s);
    let mut out = Vec::new();
    let mut cjk: Vec<char> = Vec::new();
    let mut word = String::new();
    let flush = |cjk: &mut Vec<char>, word: &mut String, out: &mut Vec<Seg>| {
        if !cjk.is_empty() {
            out.push(Seg::Cjk(std::mem::take(cjk)));
        }
        if !word.is_empty() {
            out.push(Seg::Word(std::mem::take(word)));
        }
    };
    for c in norm.chars() {
        if is_cjk(c) {
            if !word.is_empty() {
                flush(&mut cjk, &mut word, &mut out);
            }
            cjk.push(c);
        } else if is_word_char(c) {
            if !cjk.is_empty() {
                flush(&mut cjk, &mut word, &mut out);
            }
            word.push(c);
        } else {
            flush(&mut cjk, &mut word, &mut out);
        }
    }
    flush(&mut cjk, &mut word, &mut out);
    out
}

/// 識別子を `_` と camelCase 境界で分割し、小文字化したパーツを返す。
pub fn split_ident(word: &str) -> Vec<String> {
    let mut parts = Vec::new();
    for piece in word.split('_').filter(|p| !p.is_empty()) {
        let chars: Vec<char> = piece.chars().collect();
        let mut cur = String::new();
        for (i, &c) in chars.iter().enumerate() {
            if i > 0 {
                let prev = chars[i - 1];
                let next = chars.get(i + 1).copied();
                let lower_to_upper =
                    (prev.is_lowercase() || prev.is_ascii_digit()) && c.is_uppercase();
                let acronym_end = prev.is_uppercase()
                    && c.is_uppercase()
                    && next.is_some_and(|n| n.is_lowercase());
                if (lower_to_upper || acronym_end) && !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur).to_lowercase());
                }
            }
            cur.push(c);
        }
        if !cur.is_empty() {
            parts.push(cur.to_lowercase());
        }
    }
    parts
}

/// 語全体＋分割パーツ（Dual Emission）。
fn word_tokens(word: &str) -> Vec<String> {
    let whole = word.to_lowercase();
    let mut out = vec![whole.clone()];
    for p in split_ident(word) {
        if p != whole && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn bigrams(run: &[char]) -> Vec<String> {
    run.windows(2).map(|w| w.iter().collect()).collect()
}

/// 索引側トークン列（空白区切り）。
pub fn index_text(s: &str) -> String {
    let mut toks: Vec<String> = Vec::new();
    for seg in segments(s) {
        match seg {
            Seg::Cjk(run) => {
                toks.extend(bigrams(&run));
                // 終端ユニグラム（索引側のみ）：1 文字クエリの前方一致を 100% 拾う
                toks.push(run[run.len() - 1].to_string());
            }
            Seg::Word(w) => toks.extend(word_tokens(&w)),
        }
    }
    toks.join(" ")
}

/// クエリ側の原子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QSeg {
    /// 2 文字以上の和文：bigram 列（終端ユニグラム無し）。
    Phrase(Vec<String>),
    /// 1 文字の和文：前方一致。
    Prefix(String),
    /// 英語・識別子：語全体（`parts` は緩和用）。
    Word { whole: String, parts: Vec<String> },
}

/// クエリ文字列を原子列に分解する。
pub fn query_segs(q: &str) -> Vec<QSeg> {
    segments(q)
        .into_iter()
        .map(|seg| match seg {
            Seg::Cjk(run) if run.len() == 1 => QSeg::Prefix(run[0].to_string()),
            Seg::Cjk(run) => QSeg::Phrase(bigrams(&run)),
            Seg::Word(w) => {
                let whole = w.to_lowercase();
                let parts = split_ident(&w)
                    .into_iter()
                    .filter(|p| *p != whole)
                    .collect();
                QSeg::Word { whole, parts }
            }
        })
        .collect()
}

/// FTS5 文字列リテラル（`"` を二重化して引用）。
pub fn quote(tok: &str) -> String {
    format!("\"{}\"", tok.replace('"', "\"\""))
}

/// 緩和段階。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 厳密フレーズ。
    L0,
    /// bigram AND。
    L1,
    /// 語 OR ＋ メタ一致必須。
    L2,
    /// 名前の編集距離 ≤ 1。
    L3,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::L0 => "L0",
            Level::L1 => "L1",
            Level::L2 => "L2",
            Level::L3 => "L3",
        }
    }
    pub fn describe(self) -> &'static str {
        match self {
            Level::L0 => "厳密フレーズ",
            Level::L1 => "bigram AND に緩和",
            Level::L2 => "語 OR（メタ一致必須）に緩和",
            Level::L3 => "名前の編集距離 ≤ 1 に緩和",
        }
    }
}

/// 1 クエリから FTS5 MATCH 式を生成する（L0〜L2）。原子が無ければ `None`。
///
/// 生のユーザー入力は一切通さず、正規化済みトークンを引用して組み立てる。
pub fn match_expr(q: &str, level: Level) -> Option<String> {
    let segs = query_segs(q);
    if segs.is_empty() {
        return None;
    }
    let expr = match level {
        Level::L0 => segs
            .iter()
            .map(|s| match s {
                QSeg::Phrase(bg) => quote(&bg.join(" ")),
                QSeg::Prefix(c) => format!("{}*", quote(c)),
                QSeg::Word { whole, .. } => quote(whole),
            })
            .collect::<Vec<_>>()
            .join(" AND "),
        Level::L1 => segs
            .iter()
            .map(|s| match s {
                QSeg::Phrase(bg) => bg
                    .iter()
                    .map(|b| quote(b))
                    .collect::<Vec<_>>()
                    .join(" AND "),
                QSeg::Prefix(c) => format!("{}*", quote(c)),
                QSeg::Word { whole, parts } if parts.len() > 1 => format!(
                    "({} OR ({}))",
                    quote(whole),
                    parts
                        .iter()
                        .map(|p| quote(p))
                        .collect::<Vec<_>>()
                        .join(" AND ")
                ),
                QSeg::Word { whole, .. } => quote(whole),
            })
            .collect::<Vec<_>>()
            .join(" AND "),
        Level::L2 => {
            let mut atoms: Vec<String> = Vec::new();
            for s in &segs {
                match s {
                    QSeg::Phrase(bg) => atoms.extend(bg.iter().map(|b| quote(b))),
                    QSeg::Prefix(c) => atoms.push(format!("{}*", quote(c))),
                    QSeg::Word { whole, parts } => {
                        atoms.push(quote(whole));
                        atoms.extend(parts.iter().map(|p| quote(p)));
                    }
                }
            }
            atoms.dedup();
            atoms.join(" OR ")
        }
        Level::L3 => return None,
    };
    Some(expr)
}

/// スニペット照合用の畳み込み済み語（空白区切りの各語）。
pub fn snippet_terms(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in segments(q) {
        match seg {
            Seg::Cjk(run) => out.push(run.iter().collect::<String>()),
            Seg::Word(w) => {
                out.push(w.to_lowercase());
                out.extend(split_ident(&w));
            }
        }
    }
    out.retain(|t| !t.is_empty());
    out.dedup();
    out
}

/// 文字単位の編集距離（Levenshtein）。
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// トークン数の概算（ASCII は 4 バイトで 1、非 ASCII は 1 文字 1）。
pub fn est_tokens(s: &str) -> usize {
    let mut ascii = 0usize;
    let mut other = 0usize;
    for c in s.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(4) + other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_index_bigrams_with_terminal_unigram() {
        assert_eq!(index_text("交通費精算"), "交通 通費 費精 精算 算");
        assert_eq!(index_text("論文"), "論文 文");
        assert_eq!(index_text("猫"), "猫");
        // 記号・改行を跨がない
        assert_eq!(index_text("設計、論文"), "設計 計 論文 文");
        // カタカナブロック内の句読点（中点・濁点記号）もランを区切り、長音・反復記号は含む
        assert_eq!(index_text("東京・大阪"), "東京 京 大阪 阪");
        assert_eq!(index_text("カ゛"), "カ");
        assert_eq!(index_text("ゲーム々"), "ゲー ーム ム々 々");
        assert!(!is_cjk('・') && !is_cjk('゠') && is_cjk('ー') && is_cjk('ヽ'));
    }

    #[test]
    fn nfkc_and_ident_dual_emission() {
        assert_eq!(index_text("getUserName"), "getusername get user name");
        assert_eq!(index_text("ＡＢＣ"), "abc");
        assert_eq!(index_text("get_user_name"), "get_user_name get user name");
        assert_eq!(index_text("HTTPServer"), "httpserver http server");
        assert_eq!(index_text("rust"), "rust");
        assert_eq!(index_text("ｶﾀｶﾅ"), "カタ タカ カナ ナ");
    }

    #[test]
    fn query_side_has_no_terminal_unigram() {
        assert_eq!(match_expr("交通", Level::L0).unwrap(), "\"交通\"");
        assert_eq!(match_expr("交通費", Level::L0).unwrap(), "\"交通 通費\"");
        assert_eq!(match_expr("精", Level::L0).unwrap(), "\"精\"*");
        assert_eq!(
            match_expr("getUserName", Level::L0).unwrap(),
            "\"getusername\""
        );
        assert_eq!(
            match_expr("交通費", Level::L1).unwrap(),
            "\"交通\" AND \"通費\""
        );
        assert_eq!(
            match_expr("getUserName", Level::L1).unwrap(),
            "(\"getusername\" OR (\"get\" AND \"user\" AND \"name\"))"
        );
        assert!(match_expr("!!!", Level::L0).is_none());
        assert!(match_expr("交通", Level::L3).is_none());
    }

    #[test]
    fn raw_fts_syntax_is_neutralized() {
        // 演算子・引用・列フィルタは正規化で落ち、トークンのみ引用される
        let e = match_expr("a\" OR b* NEAR(c) {meta}:x", Level::L0).unwrap();
        assert_eq!(
            e,
            "\"a\" AND \"or\" AND \"b\" AND \"near\" AND \"c\" AND \"meta\" AND \"x\""
        );
    }

    #[test]
    fn edit_distance_and_tokens() {
        assert_eq!(edit_distance("設計書", "設計"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(est_tokens("abcd"), 1);
        assert_eq!(est_tokens("日本"), 2);
    }
}
