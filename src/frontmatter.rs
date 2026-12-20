//! フラット YAML frontmatter の分割・解析・書き出し。
//!
//! L0（frontmatter 無し）を許容し、読み取り時に一切書き換えない。

use serde_yaml_ng::{Mapping, Value};

/// frontmatter 分割結果（バイト列ベース）。
#[derive(Debug, PartialEq, Eq)]
pub enum Split<'a> {
    /// frontmatter 無し（L0）。本文はファイル全体。
    None { body: &'a [u8] },
    /// 閉じ境界まで揃った frontmatter。`body` は閉じ境界行の直後〜末尾の生バイト。
    Some { yaml: &'a [u8], body: &'a [u8] },
    /// 開き境界はあるが閉じ境界が無い（構文破壊）。
    Unterminated,
}

fn strip_eol(line: &[u8]) -> &[u8] {
    let l = line.strip_suffix(b"\n").unwrap_or(line);
    l.strip_suffix(b"\r").unwrap_or(l)
}

/// 先頭が `---` 行なら frontmatter として分割する。
pub fn split(data: &[u8]) -> Split<'_> {
    let data_nobom = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    let first_end = match data_nobom.iter().position(|&b| b == b'\n') {
        Some(i) => i + 1,
        None => {
            return if strip_eol(data_nobom) == b"---" {
                Split::Unterminated
            } else {
                Split::None { body: data }
            };
        }
    };
    if strip_eol(&data_nobom[..first_end]) != b"---" {
        return Split::None { body: data };
    }
    let mut pos = first_end;
    while pos < data_nobom.len() {
        let end = data_nobom[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|i| pos + i + 1)
            .unwrap_or(data_nobom.len());
        let line = strip_eol(&data_nobom[pos..end]);
        if line == b"---" || line == b"..." {
            return Split::Some {
                yaml: &data_nobom[first_end..pos],
                body: &data_nobom[end..],
            };
        }
        pos = end;
    }
    Split::Unterminated
}

/// 解析済み frontmatter。
#[derive(Debug, Clone, Default)]
pub struct Frontmatter {
    pub map: Mapping,
}

impl Frontmatter {
    pub fn get_str(&self, key: &str) -> Option<String> {
        match self.map.get(Value::String(key.into()))? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            Value::Tagged(t) => match &t.value {
                Value::String(s) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn get_list(&self, key: &str) -> Vec<String> {
        match self.map.get(Value::String(key.into())) {
            Some(Value::Sequence(seq)) => seq
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        }
    }
}

/// 解析結果。
#[derive(Debug)]
pub enum Parsed<'a> {
    /// L0：frontmatter 無し。
    Plain { body: &'a [u8] },
    /// 正常な frontmatter。
    Ok { fm: Frontmatter, body: &'a [u8] },
    /// 壊れた frontmatter（理由付き）。
    Broken(String),
}

pub fn parse(data: &[u8]) -> Parsed<'_> {
    match split(data) {
        Split::None { body } => Parsed::Plain { body },
        Split::Unterminated => Parsed::Broken("frontmatter の閉じ境界 `---` がありません".into()),
        Split::Some { yaml, body } => {
            let text = match std::str::from_utf8(yaml) {
                Ok(t) => t,
                Err(_) => return Parsed::Broken("frontmatter が UTF-8 ではありません".into()),
            };
            if text.trim().is_empty() {
                return Parsed::Ok {
                    fm: Frontmatter::default(),
                    body,
                };
            }
            match serde_yaml_ng::from_str::<Value>(text) {
                Ok(Value::Mapping(map)) => Parsed::Ok {
                    fm: Frontmatter { map },
                    body,
                },
                Ok(Value::Null) => Parsed::Ok {
                    fm: Frontmatter::default(),
                    body,
                },
                Ok(_) => Parsed::Broken("frontmatter がマッピングではありません".into()),
                Err(e) => Parsed::Broken(format!("YAML 構文エラー: {e}")),
            }
        }
    }
}

/// 書き出し用の値。
pub enum FmValue {
    /// そのままの文字列（必要なら引用）。
    Str(String),
    /// フロー配列。
    List(Vec<String>),
}

/// YAML スカラーとして安全に書き出す（必要時のみ JSON 互換の二重引用）。
pub fn yaml_scalar(s: &str) -> String {
    let reserved = matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~" | ""
    );
    let plain_ok = !reserved
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '+' | '/'))
        && !s.contains(": ")
        && !s.ends_with(':');
    if plain_ok {
        s.to_string()
    } else {
        serde_json::to_string(s).expect("string serializes")
    }
}

/// フラット YAML frontmatter を生成する。空値・空配列のキーは書き出さない。
pub fn render(fields: &[(&str, FmValue)]) -> String {
    let mut out = String::from("---\n");
    for (k, v) in fields {
        match v {
            FmValue::Str(s) if !s.is_empty() => {
                out.push_str(&format!("{k}: {}\n", yaml_scalar(s)));
            }
            FmValue::List(items) => {
                let items: Vec<String> = items
                    .iter()
                    .filter(|s| !s.is_empty())
                    .map(|s| yaml_scalar(s))
                    .collect();
                if !items.is_empty() {
                    out.push_str(&format!("{k}: [{}]\n", items.join(", ")));
                }
            }
            _ => {}
        }
    }
    out.push_str("---\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_variants() {
        assert_eq!(split(b"hello"), Split::None { body: b"hello" });
        assert_eq!(
            split(b"---\na: 1\n---\nbody\n"),
            Split::Some {
                yaml: b"a: 1\n",
                body: b"body\n"
            }
        );
        assert_eq!(split(b"---\na: 1\n"), Split::Unterminated);
        assert_eq!(
            split(b"---\r\na: 1\r\n---\r\nx"),
            Split::Some {
                yaml: b"a: 1\r\n",
                body: b"x"
            }
        );
    }

    #[test]
    fn parse_broken_and_ok() {
        assert!(matches!(parse(b"---\na: [1\n---\n"), Parsed::Broken(_)));
        assert!(matches!(parse(b"---\n- a\n---\n"), Parsed::Broken(_)));
        assert!(matches!(parse(b"plain text"), Parsed::Plain { .. }));
        match parse(b"---\nid: 01ABC\ntags: [a, b]\n---\nx") {
            Parsed::Ok { fm, body } => {
                assert_eq!(fm.get_str("id").as_deref(), Some("01ABC"));
                assert_eq!(fm.get_list("tags"), vec!["a", "b"]);
                assert_eq!(body, b"x");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn render_skips_empty_and_roundtrips() {
        let s = render(&[
            ("id", FmValue::Str("01J".into())),
            ("tags", FmValue::List(vec![])),
            ("aliases", FmValue::List(vec!["a: b".into(), "yes".into()])),
            ("by", FmValue::Str("agent:claude".into())),
            ("status", FmValue::Str(String::new())),
            ("created", FmValue::Str("2026-12-21T09:12:33+09:00".into())),
        ]);
        assert!(!s.contains("tags"));
        assert!(!s.contains("status"));
        match parse(s.as_bytes()) {
            Parsed::Ok { fm, .. } => {
                assert_eq!(fm.get_list("aliases"), vec!["a: b", "yes"]);
                assert_eq!(fm.get_str("by").as_deref(), Some("agent:claude"));
                assert_eq!(
                    fm.get_str("created").as_deref(),
                    Some("2026-12-21T09:12:33+09:00")
                );
            }
            other => panic!("{other:?}"),
        }
    }
}
