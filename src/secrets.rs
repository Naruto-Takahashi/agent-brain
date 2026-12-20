//! Rust 内蔵シークレットスキャナ（常時実行）と `gitleaks` 連携。

use crate::error::{AppError, AppResult};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const GITLEAKS_ENV: &str = "AGENT_BRAIN_GITLEAKS";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub rule: &'static str,
    pub line: usize,
}

struct Rule {
    id: &'static str,
    re: Regex,
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let r = |id, pat: &str| Rule {
            id,
            re: Regex::new(pat).expect("valid regex"),
        };
        vec![
            r("aws-access-key-id", r"\b(?:AKIA|ASIA|ABIA|ACCA)[0-9A-Z]{16}\b"),
            r("github-token", r"\bgh[pousr]_[A-Za-z0-9]{36,255}\b"),
            r("github-fine-grained-pat", r"\bgithub_pat_[A-Za-z0-9_]{82}\b"),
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
            r#"(?i)\b(?:api[_-]?key|secret|token|password|passwd|access[_-]?key|client[_-]?secret)\b["']?\s*[:=]\s*["']?([A-Za-z0-9+/_\-=]{20,})"#,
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

/// 内容を走査して検出結果を返す（シークレット値そのものは返さない＝redact）。
pub fn scan(data: &[u8]) -> Vec<Finding> {
    if data.contains(&0) {
        return Vec::new(); // バイナリは対象外（gitleaks に委ねる）
    }
    let text = String::from_utf8_lossy(data);
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        for rule in rules() {
            if rule.re.is_match(line) {
                out.push(Finding {
                    rule: rule.id,
                    line: i + 1,
                });
            }
        }
        for cap in assignment_re().captures_iter(line) {
            let v = &cap[1];
            let classes = [
                v.chars().any(|c| c.is_ascii_lowercase()),
                v.chars().any(|c| c.is_ascii_uppercase()),
                v.chars().any(|c| c.is_ascii_digit()),
            ]
            .iter()
            .filter(|b| **b)
            .count();
            if entropy(v) >= 4.0 && classes >= 3 {
                out.push(Finding {
                    rule: "generic-high-entropy-secret",
                    line: i + 1,
                });
            }
        }
    }
    out.dedup();
    out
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
}

/// 一時展開した HEAD 由来の設定で gitleaks を実行する。
///
/// `config_toml` は HEAD の `.gitleaks.toml`（無ければ既定ルール）、
/// `ignore` は HEAD の `.gitleaksignore`（無ければ空）。
pub fn run_gitleaks(
    bin: &Path,
    repo: &Path,
    mode_args: &[String],
    config_toml: Option<&[u8]>,
    ignore: Option<&[u8]>,
) -> AppResult<GitleaksResult> {
    let tmp = std::env::temp_dir().join(format!(
        "brain-gitleaks-{}-{}",
        std::process::id(),
        ulid::Ulid::new()
    ));
    std::fs::create_dir_all(&tmp)?;
    let cfg = tmp.join("gitleaks.toml");
    std::fs::write(
        &cfg,
        config_toml.unwrap_or(b"[extend]\nuseDefault = true\n"),
    )?;
    let ign_dir = tmp.join("ignore");
    std::fs::create_dir_all(&ign_dir)?;
    std::fs::write(ign_dir.join(".gitleaksignore"), ignore.unwrap_or(b""))?;

    const LEAK_EXIT: i32 = 77;
    let out = Command::new(bin)
        .current_dir(repo)
        .arg("git")
        .args(mode_args)
        .args([
            "--redact",
            "--no-banner",
            "--no-color",
            "--log-level",
            "warn",
        ])
        .arg("--exit-code")
        .arg(LEAK_EXIT.to_string())
        .arg("--config")
        .arg(&cfg)
        .arg("--gitleaks-ignore-path")
        .arg(&ign_dir)
        .arg(repo)
        .env_remove("GITLEAKS_CONFIG")
        .env_remove("GITLEAKS_CONFIG_TOML")
        .stdin(Stdio::null())
        .output();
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
}
