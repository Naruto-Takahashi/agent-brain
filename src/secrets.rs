//! Rust 内蔵シークレットスキャナ（常時実行）と `gitleaks` 連携。

use crate::error::{AppError, AppResult};
use regex::Regex;
use regex::bytes::Regex as BytesRegex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const GITLEAKS_ENV: &str = "AGENT_BRAIN_GITLEAKS";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub line: usize,
}

/// 走査結果。`limited` は一部のルールを適用できなかった理由（未検査形式の通知）。
#[derive(Debug, Default)]
pub struct ScanReport {
    pub findings: Vec<Finding>,
    pub limited: Option<&'static str>,
}

struct Rule {
    id: &'static str,
    re: BytesRegex,
}

/// 既知形式：ASCII のみで構成されるため、バイト列（バイナリ・非 UTF-8 含む）にそのまま適用する。
fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let r = |id, pat: &str| Rule {
            id,
            re: BytesRegex::new(&format!("(?-u){pat}")).expect("valid regex"),
        };
        vec![
            r("aws-access-key-id", r"\b(?:AKIA|ASIA|ABIA|ACCA|AGPA|AIDA|AIPA|ANPA|ANVA|AROA)[0-9A-Z]{16}\b"),
            r("github-token", r"\bgh[pousr]_[A-Za-z0-9]{36,255}\b"),
            r("github-fine-grained-pat", r"\bgithub_pat_[A-Za-z0-9_]{82}\b"),
            r("gitlab-pat", r"\bglpat-[0-9A-Za-z_\-]{20}\b"),
            r("npm-token", r"\bnpm_[A-Za-z0-9]{36}\b"),
            r("anthropic-api-key", r"\bsk-ant-[A-Za-z0-9_\-]{32,}"),
            r("openai-api-key", r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{20,}T3BlbkFJ[A-Za-z0-9_\-]{20,}"),
            r("openai-api-key", r"\bsk-proj-[A-Za-z0-9_\-]{40,}"),
            r("slack-token", r"\bxox[baprs]-[0-9A-Za-z\-]{10,}"),
            r("google-api-key", r"\bAIza[0-9A-Za-z_\-]{35}\b"),
            r("stripe-secret-key", r"\b(?:sk|rk)_live_[0-9A-Za-z]{24,}\b"),
            r(
                "private-key",
                r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED |PGP )?PRIVATE KEY(?: BLOCK)?-----",
            ),
        ]
    })
}

fn assignment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(?:api[_-]?key|secret|token|password|passwd|access[_-]?key|client[_-]?secret|private[_-]?key|auth)\b["']?\s*[:=]\s*["']?([A-Za-z0-9+/_\-=]{20,})"#,
        )
        .expect("valid regex")
    })
}

/// Shannon エントロピー（bit/char）。
pub fn entropy(s: &str) -> f64 {
    let mut counts = [0usize; 256];
    for b in s.bytes() {
        counts[b as usize] += 1;
    }
    let n = s.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

/// 例示・プレースホルダとして書かれがちな値（これだけで反応させない）。
fn is_placeholder(v: &str) -> bool {
    let l = v.to_ascii_lowercase();
    [
        "example",
        "placeholder",
        "changeme",
        "yourkey",
        "your_key",
        "xxxxxxxx",
    ]
    .iter()
    .any(|w| l.contains(w))
}

/// 汎用ルール：代入形式の値を、文字種数ではなく長さ・エントロピーで判定する。
fn generic_secret(v: &str) -> bool {
    if is_placeholder(v) {
        return false;
    }
    let classes = [
        v.bytes().any(|c| c.is_ascii_lowercase()),
        v.bytes().any(|c| c.is_ascii_uppercase()),
        v.bytes().any(|c| c.is_ascii_digit()),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    // 長い値は 2 種以上でも検出、短めの値は従来どおり 3 種を要求する。
    (entropy(v) >= 4.0 && classes >= 3) || (v.len() >= 32 && entropy(v) >= 3.6 && classes >= 2)
}

/// UTF-16（BOM あり、または NUL が大半を占める）を文字列へ。判定できなければ `None`。
fn decode_utf16(data: &[u8]) -> Option<String> {
    let (le, body) = match data {
        [0xFF, 0xFE, rest @ ..] => (true, rest),
        [0xFE, 0xFF, rest @ ..] => (false, rest),
        _ => {
            if data.len() < 4 {
                return None;
            }
            let nul_even = data.iter().step_by(2).filter(|b| **b == 0).count();
            let nul_odd = data.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
            let half = data.len() / 4;
            if nul_odd >= half && nul_even == 0 {
                (true, data)
            } else if nul_even >= half && nul_odd == 0 {
                (false, data)
            } else {
                return None;
            }
        }
    };
    let (pairs, _) = body.as_chunks::<2>();
    let units = pairs.iter().map(|&c| {
        if le {
            u16::from_le_bytes(c)
        } else {
            u16::from_be_bytes(c)
        }
    });
    Some(
        char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect(),
    )
}

fn line_of(data: &[u8], offset: usize) -> usize {
    1 + data[..offset].iter().filter(|&&b| b == b'\n').count()
}

fn scan_known(data: &[u8], out: &mut Vec<Finding>) {
    for rule in rules() {
        for m in rule.re.find_iter(data) {
            out.push(Finding {
                rule: rule.id,
                line: line_of(data, m.start()),
            });
        }
    }
}

fn scan_generic(text: &str, out: &mut Vec<Finding>) {
    for (i, line) in text.lines().enumerate() {
        for cap in assignment_re().captures_iter(line) {
            if generic_secret(&cap[1]) {
                out.push(Finding {
                    rule: "generic-high-entropy-secret",
                    line: i + 1,
                });
            }
        }
    }
}

/// 内容を走査して検出結果を返す（シークレット値そのものは返さない＝redact）。
///
/// 既知形式はバイト列全体（バイナリ・非 UTF-8 を含む）に、UTF-16 は復号してから、
/// 汎用ルールはテキスト（UTF-8 / UTF-16）にだけ適用する。適用できなかった場合は `limited` で通知する。
pub fn scan_report(data: &[u8]) -> ScanReport {
    let mut findings = Vec::new();
    let mut limited = None;
    scan_known(data, &mut findings);
    if let Some(text) = decode_utf16(data) {
        scan_known(text.as_bytes(), &mut findings);
        scan_generic(&text, &mut findings);
    } else if data.contains(&0) {
        limited = Some("バイナリのため既知形式のみ検査（汎用ルール未適用）");
    } else {
        match std::str::from_utf8(data) {
            Ok(t) => scan_generic(t, &mut findings),
            Err(_) => {
                limited = Some("UTF-8/UTF-16 以外のエンコーディングのため既知形式のみ検査");
                scan_generic(&String::from_utf8_lossy(data), &mut findings);
            }
        }
    }
    findings.sort_by(|a, b| (a.line, a.rule).cmp(&(b.line, b.rule)));
    findings.dedup();
    ScanReport { findings, limited }
}

#[cfg(test)]
pub fn scan(data: &[u8]) -> Vec<Finding> {
    scan_report(data).findings
}

/// gitleaks 実行ファイルを探す（`AGENT_BRAIN_GITLEAKS` → PATH）。
pub fn find_gitleaks() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(GITLEAKS_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    which("gitleaks")
}

pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// gitleaks の実行結果。
pub enum GitleaksResult {
    Clean,
    Leaks(String),
    /// 信頼済み設定として受け入れられない（外部参照など）。
    Rejected(String),
}

/// gitleaks 設定が外部ファイル・URL を参照していないか検査する。
///
/// `extend.path` / `extend.url` は呼び出し側の作業ツリーやネットワークに依存するため拒否し、
/// 許可するのは `extend.useDefault` / `extend.disabledRules` のみとする。
fn validate_config(toml_text: &str) -> Result<(), String> {
    let v: toml::Value = toml::from_str(toml_text)
        .map_err(|e| format!("base の .gitleaks.toml を解析できません: {e}"))?;
    if let Some(ext) = v.get("extend").and_then(|e| e.as_table()) {
        for k in ext.keys() {
            if !matches!(k.as_str(), "useDefault" | "disabledRules") {
                return Err(format!(
                    "base の .gitleaks.toml の extend.{k} は使えません（外部参照は作業ツリー・環境に依存するため拒否）"
                ));
            }
        }
    }
    Ok(())
}

/// base 由来の設定だけで gitleaks を実行する。
///
/// - 走査元は一時ディレクトリ（`.git` ファイルで本物の gitdir を指すだけ）にして、
///   作業ツリーの `.gitleaksignore` を読ませない。
/// - 設定・ignore は base のものを一時展開して明示指定し、`gitleaks:allow` インライン許可も無効化する。
/// - `GITLEAKS_*` 環境変数は引き継がない。
pub fn run_gitleaks(
    bin: &Path,
    repo: &Path,
    mode_args: &[String],
    config_toml: Option<&[u8]>,
    ignore: Option<&[u8]>,
) -> AppResult<GitleaksResult> {
    if let Some(cfg) = config_toml
        && let Err(msg) = validate_config(&String::from_utf8_lossy(cfg))
    {
        return Ok(GitleaksResult::Rejected(msg));
    }
    let gitdir = crate::git::must(repo, &["rev-parse", "--absolute-git-dir"])?;
    let gitdir = String::from_utf8_lossy(&gitdir).trim_end().to_string();

    let tmp = std::env::temp_dir().join(format!(
        "brain-gitleaks-{}-{}",
        std::process::id(),
        ulid::Ulid::new()
    ));
    let source = tmp.join("source");
    std::fs::create_dir_all(&source)?;
    std::fs::write(source.join(".git"), format!("gitdir: {gitdir}\n"))?;
    let cfg = tmp.join("gitleaks.toml");
    std::fs::write(
        &cfg,
        config_toml.unwrap_or(b"[extend]\nuseDefault = true\n"),
    )?;
    let ign_dir = tmp.join("ignore");
    std::fs::create_dir_all(&ign_dir)?;
    std::fs::write(ign_dir.join(".gitleaksignore"), ignore.unwrap_or(b""))?;

    const LEAK_EXIT: i32 = 77;
    let mut cmd = Command::new(bin);
    cmd.current_dir(&source)
        .arg("git")
        .args(mode_args)
        .args([
            "--redact",
            "--no-banner",
            "--no-color",
            "--ignore-gitleaks-allow",
            "--log-level",
            "warn",
        ])
        .arg("--exit-code")
        .arg(LEAK_EXIT.to_string())
        .arg("--config")
        .arg(&cfg)
        .arg("--gitleaks-ignore-path")
        .arg(&ign_dir)
        .arg(&source)
        .stdin(Stdio::null());
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("GITLEAKS_") {
            cmd.env_remove(k);
        }
    }
    let out = cmd.output();
    let _ = std::fs::remove_dir_all(&tmp);
    let out = out.map_err(|e| AppError::runtime(format!("gitleaks を実行できません: {e}")))?;
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    match out.status.code() {
        Some(0) => Ok(GitleaksResult::Clean),
        Some(LEAK_EXIT) => Ok(GitleaksResult::Leaks(log.trim().to_string())),
        _ => Err(AppError::runtime(format!(
            "gitleaks が異常終了しました: {}",
            log.trim()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(prefix: &str, body: &str) -> String {
        format!("{prefix}{body}")
    }

    #[test]
    fn detects_known_formats() {
        let aws = fake("AKIA", "Z7Q2M4N6P8R0T2V4");
        assert_eq!(
            scan(format!("key = {aws}\n").as_bytes())[0].rule,
            "aws-access-key-id"
        );
        let gh = fake("ghp_", &"a1B2c3D4e5".repeat(4)[..36]);
        assert_eq!(scan(gh.as_bytes())[0].rule, "github-token");
        let pk = fake("-----BEGIN OPENSSH ", "PRIVATE KEY-----");
        assert_eq!(scan(pk.as_bytes())[0].rule, "private-key");
        let ant = fake("sk-ant-", &"api03xYz9".repeat(5));
        assert_eq!(scan(ant.as_bytes())[0].rule, "anthropic-api-key");
    }

    #[test]
    fn high_entropy_assignment() {
        let line = fake("api_key = \"", "Zx8Qp2Lm7Wv4Rt9Kc3Bn6Hy1\"");
        assert!(
            scan(line.as_bytes())
                .iter()
                .any(|f| f.rule == "generic-high-entropy-secret")
        );
        assert!(scan(b"password = aaaaaaaaaaaaaaaaaaaaaaaa").is_empty());
    }

    #[test]
    fn ignores_plain_text_but_not_inline_allow() {
        assert!(scan("ULID 01JFZ8Q3K7ZM4T2V9XWB6N1C5D と日本語".as_bytes()).is_empty());
        // 内蔵スキャナはインライン許可コメントで迂回できない
        let aws = fake("AKIA", "Z7Q2M4N6P8R0T2V4");
        assert!(!scan(format!("{aws} # gitleaks:allow").as_bytes()).is_empty());
    }

    fn utf16le(s: &str, bom: bool) -> Vec<u8> {
        let mut v = if bom { vec![0xFF, 0xFE] } else { vec![] };
        for u in s.encode_utf16() {
            v.extend(u.to_le_bytes());
        }
        v
    }

    #[test]
    fn scans_binary_and_utf16_and_reports_limits() {
        let aws = fake("AKIA", "Z7Q2M4N6P8R0T2V4");
        // NUL を含むバイナリ内の既知形式も検出し、汎用ルール未適用を通知する
        let mut bin = vec![0u8, 1, 2, 0];
        bin.extend(aws.as_bytes());
        bin.push(0);
        let r = scan_report(&bin);
        assert_eq!(r.findings[0].rule, "aws-access-key-id");
        assert!(r.limited.is_some());
        // UTF-16（BOM あり・なし）は復号して検査
        for bom in [true, false] {
            let r = scan_report(&utf16le(&format!("key = {aws}\n"), bom));
            assert!(
                r.findings.iter().any(|f| f.rule == "aws-access-key-id"),
                "bom={bom}"
            );
            assert!(r.limited.is_none());
        }
        // 非 UTF-8（Latin-1 など）でも既知形式は検出
        let mut l1 = vec![0xE9u8, b' '];
        l1.extend(aws.as_bytes());
        let r = scan_report(&l1);
        assert_eq!(r.findings[0].rule, "aws-access-key-id");
        assert!(r.limited.is_some());
    }

    #[test]
    fn generic_rule_corpus() {
        // 陽性：2 種類の文字種でも十分長くエントロピーが高ければ検出
        let long = "q8zk2m4x9vb7n3c5l1j6h0g8f2d4s7a9"; // 小文字＋数字のみ・32 文字
        assert!(
            scan(format!("token: {long}").as_bytes())
                .iter()
                .any(|f| f.rule == "generic-high-entropy-secret")
        );
        // 陰性：例示・プレースホルダ・低エントロピー
        for neg in [
            "api_key = \"YOUR_API_KEY_EXAMPLE_PLACEHOLDER_1234\"",
            "password = changeme123456789012345",
            "token = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "secret = abababababababababababab",
        ] {
            assert!(scan(neg.as_bytes()).is_empty(), "{neg}");
        }
    }
}
