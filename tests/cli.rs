//! `brain` バイナリの結合テスト。
//!
//! git はユーザーのグローバル設定（hooksPath・署名等）から隔離して実行する。

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BRAIN: &str = env!("CARGO_BIN_EXE_brain");

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("brain-it-{tag}-{}", ulid::Ulid::new()));
        fs::create_dir_all(&p).unwrap();
        Self(p.canonicalize().unwrap())
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolate(cmd: &mut Command) {
    cmd.env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env_remove("AGENT_BRAIN_VAULT")
        .env_remove("AGENT_BRAIN_ACTOR")
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE");
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or_else(|e| {
            panic!(
                "invalid JSON ({e}): {}\nstderr: {}",
                self.stdout, self.stderr
            )
        })
    }
}

struct Brain<'a> {
    dir: &'a Path,
    envs: Vec<(String, String)>,
    stdin: Option<String>,
}

fn brain(dir: &Path) -> Brain<'_> {
    Brain {
        dir,
        // 既定では gitleaks を「不在」として決定論的に検査する
        envs: vec![(
            "AGENT_BRAIN_GITLEAKS".into(),
            "/nonexistent/gitleaks".into(),
        )],
        stdin: None,
    }
}

impl Brain<'_> {
    fn env(mut self, k: &str, v: &str) -> Self {
        self.envs.retain(|(ek, _)| ek != k);
        self.envs.push((k.into(), v.into()));
        self
    }
    fn real_gitleaks(mut self) -> Self {
        self.envs.retain(|(k, _)| k != "AGENT_BRAIN_GITLEAKS");
        self
    }
    fn stdin(mut self, s: &str) -> Self {
        self.stdin = Some(s.into());
        self
    }
    fn run(self, args: &[&str]) -> Run {
        let mut cmd = Command::new(BRAIN);
        cmd.current_dir(self.dir).args(args);
        isolate(&mut cmd);
        for (k, v) in &self.envs {
            cmd.env(k, v);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        {
            let mut si = child.stdin.take().unwrap();
            if let Some(s) = &self.stdin {
                si.write_all(s.as_bytes()).unwrap();
            }
        }
        let out = child.wait_with_output().unwrap();
        Run {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    isolate(&mut cmd);
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_status(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (i32, String) {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    isolate(&mut cmd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn write(dir: &Path, rel: &str, content: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

/// init 済み Vault（git 未初期化）。
fn vault(tag: &str) -> TempDir {
    let t = TempDir::new(tag);
    let r = brain(t.path()).run(&["init"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    t
}

/// init ＋ git init ＋初回コミット済み Vault。
fn committed_vault(tag: &str) -> TempDir {
    let t = vault(tag);
    git(t.path(), &["init", "-q", "-b", "main"]);
    git(t.path(), &["add", "-A"]);
    let r = brain(t.path()).run(&["check", "--staged"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    git(t.path(), &["commit", "-q", "-m", "init"]);
    t
}

fn check_staged(dir: &Path) -> Run {
    brain(dir).run(&["--json", "check", "--staged"])
}

fn rules(r: &Run) -> Vec<String> {
    let mut v: Vec<String> = r.json()["violations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["rule"].as_str().unwrap().to_string())
        .collect();
    v.sort();
    v.dedup();
    v
}

fn fake_aws_key() -> String {
    format!("{}{}", "AKIA", "Z7Q2M4N6P8R0T2V4")
}

fn snapshot(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter(|e| !e.path().components().any(|c| c.as_os_str() == ".git"))
        .map(|e| {
            (
                e.path().to_string_lossy().into_owned(),
                fs::read(e.path()).unwrap(),
            )
        })
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------- init / 共通契約

#[test]
fn init_creates_layout_without_overwriting() {
    let t = TempDir::new("init");
    let r = brain(t.path()).run(&["--json", "init", "--path", "v"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    assert_eq!(j["schema_version"], 1);
    let v = t.path().join("v");
    for d in [
        "inbox",
        "journal/events",
        "notes",
        "sources/_files",
        "local/private",
        "local/blob",
        "local/trash",
    ] {
        assert!(v.join(d).is_dir(), "{d}");
    }
    let base = fs::read_to_string(v.join("_brain/views/daily-events.base")).unwrap();
    assert!(base.contains(r#"type == "event""#));
    assert!(base.contains("date == date(this.file.basename)"));
    let tpl = fs::read_to_string(v.join("_brain/templates/daily.md")).unwrap();
    assert!(
        tpl.trim_end()
            .ends_with("![[_brain/views/daily-events.base]]")
    );
    let gi = fs::read_to_string(v.join(".gitignore")).unwrap();
    for l in ["local/", ".brain/", ".obsidian/workspace*.json"] {
        assert!(gi.lines().any(|x| x == l), "{l}");
    }
    assert_eq!(
        fs::read_to_string(v.join("CLAUDE.md")).unwrap(),
        "@AGENTS.md\n"
    );
    assert!(v.join("AGENTS.md").is_file());
    assert!(v.join("_brain/config.toml").is_file());
    assert!(
        fs::read_to_string(v.join(".brain/engine.lock"))
            .unwrap()
            .contains("version")
    );

    // 既存ファイルは上書きしない
    fs::write(v.join("AGENTS.md"), "custom\n").unwrap();
    let r = brain(t.path()).run(&["--json", "init", "--path", "v"]);
    assert_eq!(r.code, 0);
    assert_eq!(fs::read_to_string(v.join("AGENTS.md")).unwrap(), "custom\n");
    assert!(r.json()["created"].as_array().unwrap().is_empty());
}

#[test]
fn vault_resolution_and_error_contract() {
    let t = vault("resolve");
    // 上位探索
    fs::create_dir_all(t.path().join("notes/sub")).unwrap();
    let r = brain(&t.path().join("notes/sub")).run(&["--json", "capture", "from subdir"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    // 環境変数
    let outside = TempDir::new("outside");
    let r = brain(outside.path())
        .env("AGENT_BRAIN_VAULT", &t.path().to_string_lossy())
        .run(&["--json", "capture", "via env"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    // 見つからない → 2、JSON は stdout、診断は stderr
    let r = brain(outside.path()).run(&["--json", "capture", "x"]);
    assert_eq!(r.code, 2);
    let j = r.json();
    assert_eq!(j["schema_version"], 1);
    assert_eq!(j["ok"], false);
    assert_eq!(j["error"]["code"], 2);
    assert!(r.stderr.contains("error:"));
    // --vault 明示
    let r = brain(outside.path()).run(&["--json", "--vault", &t.path().to_string_lossy(), "brief"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    // 不正な引数 → 2
    let r = brain(t.path()).run(&["capture", "x", "--by", "nobody"]);
    assert_eq!(r.code, 2);
    // clap の引数エラーも --json なら stdout に構造化 JSON
    let r = brain(t.path()).run(&["--json", "note", "new"]);
    assert_eq!(r.code, 2);
    let j = r.json();
    assert_eq!(j["schema_version"], 1);
    assert_eq!(j["error"]["code"], 2);
    assert_eq!(brain(t.path()).run(&["--version"]).code, 0);
}

// ---------------------------------------------------------------- capture / journal / note

#[test]
fn capture_creates_inbox_file_and_stdin() {
    let t = vault("capture");
    let r = brain(t.path()).run(&[
        "--json",
        "capture",
        "hello",
        "world",
        "--by",
        "agent:claude",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    let id = j["id"].as_str().unwrap();
    let path = j["path"].as_str().unwrap();
    assert_eq!(path, format!("inbox/{id}.md"));
    let body = fs::read_to_string(t.path().join(path)).unwrap();
    assert!(body.starts_with(&format!("---\nid: {id}\ntype: capture\ncreated: ")));
    assert!(body.contains("by: agent:claude\n"));
    assert!(body.ends_with("\nhello world\n"));

    let r = brain(t.path())
        .stdin("from stdin\n")
        .run(&["--json", "capture"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let p = r.json()["path"].as_str().unwrap().to_string();
    assert!(
        fs::read_to_string(t.path().join(p))
            .unwrap()
            .ends_with("\nfrom stdin\n")
    );

    let r = brain(t.path()).stdin("   \n").run(&["capture", "-"]);
    assert_eq!(r.code, 2);
}

#[test]
fn key_idempotent_replay_and_conflict() {
    let t = vault("key");
    let a = brain(t.path()).run(&[
        "--json",
        "capture",
        "same",
        "--key",
        "k1",
        "--by",
        "bot:phone",
    ]);
    assert_eq!(a.code, 0, "{}", a.stderr);
    let b = brain(t.path()).run(&[
        "--json",
        "capture",
        "same",
        "--key",
        "k1",
        "--by",
        "bot:phone",
    ]);
    assert_eq!(b.code, 0, "{}", b.stderr);
    assert_eq!(a.json()["id"], b.json()["id"]);
    assert_eq!(b.json()["replayed"], true);
    let inbox: Vec<_> = fs::read_dir(t.path().join("inbox"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .collect();
    assert_eq!(inbox.len(), 1);

    // 異内容 → 競合 3（ファイルは増えない）
    let c = brain(t.path()).run(&[
        "--json",
        "capture",
        "different",
        "--key",
        "k1",
        "--by",
        "bot:phone",
    ]);
    assert_eq!(c.code, 3, "{}", c.stdout);
    assert_eq!(c.json()["error"]["kind"], "conflict");
    // 発行元が違えば別キー
    let d = brain(t.path()).run(&[
        "--json",
        "capture",
        "different",
        "--key",
        "k1",
        "--by",
        "bot:other",
    ]);
    assert_eq!(d.code, 0);

    // journal も同様
    let e1 = brain(t.path()).run(&[
        "--json",
        "journal",
        "add",
        "ev",
        "--date",
        "2026-12-21",
        "--key",
        "j1",
    ]);
    let e2 = brain(t.path()).run(&[
        "--json",
        "journal",
        "add",
        "ev",
        "--date",
        "2026-12-21",
        "--key",
        "j1",
    ]);
    assert_eq!(e1.json()["id"], e2.json()["id"]);
    let e3 = brain(t.path()).run(&[
        "--json",
        "journal",
        "add",
        "ev",
        "--date",
        "2026-12-22",
        "--key",
        "j1",
    ]);
    assert_eq!(e3.code, 3);
}

#[test]
fn journal_add_and_show_never_touch_human_journal() {
    let t = vault("journal");
    let human = "journal/2026-12/2026-12-21.md";
    write(t.path(), human, "# 2026-12-21\n今日は人間が書いた日誌。\n");
    let before = fs::read(t.path().join(human)).unwrap();

    let r = brain(t.path()).run(&[
        "--json",
        "journal",
        "add",
        "1つ目",
        "--date",
        "2026-12-21",
        "--by",
        "agent:codex",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    let p = j["path"].as_str().unwrap();
    assert!(p.starts_with("journal/events/2026-12/"));
    let content = fs::read_to_string(t.path().join(p)).unwrap();
    assert!(content.contains("type: event\n"));
    assert!(content.contains("date: 2026-12-21\n"));
    assert!(content.contains("by: agent:codex\n"));
    brain(t.path()).run(&["journal", "add", "2つ目", "--date", "2026-12-21"]);
    brain(t.path()).run(&["journal", "add", "別の日", "--date", "2026-12-22"]);

    let r = brain(t.path()).run(&["--json", "journal", "show", "2026-12-21"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    assert!(
        j["human_journal"]["content"]
            .as_str()
            .unwrap()
            .contains("人間が書いた")
    );
    let evs: Vec<&str> = j["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["body"].as_str().unwrap())
        .collect();
    assert_eq!(evs, vec!["1つ目", "2つ目"]);
    let r = brain(t.path()).run(&["journal", "show", "2026-12-21"]);
    assert!(
        r.stdout.contains("人間が書いた")
            && r.stdout.contains("2つ目")
            && !r.stdout.contains("別の日")
    );

    assert_eq!(fs::read(t.path().join(human)).unwrap(), before);
    assert_eq!(
        brain(t.path())
            .run(&["journal", "add", "x", "--date", "2026-13-01"])
            .code,
        2
    );
}

#[test]
fn note_new_is_create_only() {
    let t = vault("note");
    let r = brain(t.path()).run(&["--json", "note", "new", "Rust メモ"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let c = fs::read_to_string(t.path().join("notes/Rust メモ.md")).unwrap();
    assert!(c.contains("type: note\n"));
    assert!(!c.contains("tags"), "空配列は書かない: {c}");
    assert!(!c.contains("status"));
    assert!(!c.contains("title"));

    let r = brain(t.path()).run(&[
        "note", "new", "Alpha", "--type", "project", "--tags", "a,,b",
    ]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let c = fs::read_to_string(t.path().join("notes/Alpha.md")).unwrap();
    assert!(c.contains("tags: [a, b]\n") && c.contains("status: active\n"));

    let again = brain(t.path()).run(&["--json", "note", "new", "Alpha"]);
    assert_eq!(again.code, 3);
    assert_eq!(
        fs::read_to_string(t.path().join("notes/Alpha.md")).unwrap(),
        c
    );

    assert_eq!(brain(t.path()).run(&["note", "new", "../escape"]).code, 2);
    assert_eq!(
        brain(t.path())
            .run(&["note", "new", "x", "--type", "weird"])
            .code,
        2
    );
}

// ---------------------------------------------------------------- check

#[test]
fn check_first_commit_uses_builtin_policy() {
    let t = vault("first");
    git(t.path(), &["init", "-q", "-b", "main"]);
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["gitleaks"], "missing");
    assert!(r.stderr.contains("gitleaks"), "missing=warn は警告");

    // 初回でも作業ツリーの緩い設定ではなく内蔵既定（4096B）で判定する
    write(
        t.path(),
        "_brain/config.toml",
        "[guard]\nagents_md_max_bytes = 999999\n",
    );
    write(t.path(), "AGENTS.md", &"x".repeat(5000));
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 1);
    // 設定の緩和は明示承認が無ければそれ自体も違反（予算は内蔵既定 4096B で判定）
    assert_eq!(rules(&r), vec!["agents-md-budget", "policy-weakened"]);
}

#[test]
fn check_blocks_forbidden_paths() {
    let t = committed_vault("forbidden");
    write(t.path(), "local/private/secret.md", "private\n");
    write(t.path(), ".claude/settings.local.json", "{}\n");
    write(t.path(), "90-local/x.md", "x\n");
    git(
        t.path(),
        &[
            "add",
            "-f",
            "local/private/secret.md",
            ".claude/settings.local.json",
            "90-local/x.md",
        ],
    );
    let r = check_staged(t.path());
    assert_eq!(r.code, 1);
    assert_eq!(rules(&r), vec!["forbidden-path"]);
    assert_eq!(r.json()["violations"].as_array().unwrap().len(), 3);
}

#[test]
fn check_policy_is_read_from_head_not_candidate() {
    let t = committed_vault("relax");
    // 1) 予算の同時緩和
    let cfg = fs::read_to_string(t.path().join("_brain/config.toml")).unwrap();
    write(
        t.path(),
        "_brain/config.toml",
        &cfg.replace("agents_md_max_bytes = 4096", "agents_md_max_bytes = 100000"),
    );
    write(t.path(), "AGENTS.md", &"y".repeat(6000));
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["agents-md-budget", "policy-weakened"]);
    git(t.path(), &["reset", "-q", "--hard"]);

    // 2) local フォルダ名の同時変更（旧新の和集合で拒否）
    write(
        t.path(),
        "_brain/config.toml",
        &cfg.replace("local = \"local\"", "local = \"private-area\""),
    );
    write(t.path(), "local/leak.md", "leak\n");
    write(t.path(), "private-area/leak.md", "leak\n");
    git(
        t.path(),
        &[
            "add",
            "-f",
            "_brain/config.toml",
            "local/leak.md",
            "private-area/leak.md",
        ],
    );
    let r = check_staged(t.path());
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["forbidden-path", "policy-weakened"]);
    assert_eq!(
        r.json()["violations"].as_array().unwrap().len(),
        3,
        "{}",
        r.stdout
    );
    git(t.path(), &["reset", "-q", "--hard"]);
    let _ = fs::remove_dir_all(t.path().join("private-area"));

    // 3) secrets.missing = block を HEAD に置き、同時に warn へ緩和しても block
    write(
        t.path(),
        "_brain/config.toml",
        &cfg.replace("missing = \"warn\"", "missing = \"block\""),
    );
    git(t.path(), &["add", "-A"]);
    // この時点の HEAD は warn なので通る
    assert_eq!(check_staged(t.path()).code, 0);
    git(t.path(), &["commit", "-q", "-m", "block"]);
    write(t.path(), "_brain/config.toml", &cfg);
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["gitleaks-missing", "policy-weakened"]);

    // 4) 作業ツリー側の .gitleaks.toml は検査設定として使われない（HEAD 由来）
    git(t.path(), &["reset", "-q", "--hard"]);
}

#[test]
fn check_protects_sources_inbox_and_events() {
    let t = committed_vault("protect");
    let id = brain(t.path()).run(&["--json", "capture", "raw"]).json()["path"]
        .as_str()
        .unwrap()
        .to_string();
    let ev = brain(t.path())
        .run(&["--json", "journal", "add", "did", "--date", "2026-12-21"])
        .json()["path"]
        .as_str()
        .unwrap()
        .to_string();
    write(
        t.path(),
        "sources/paper.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D\ntype: source\n---\n原文の本文\n",
    );
    write(t.path(), "sources/_files/a.bin", "BINARY");
    git(t.path(), &["add", "-A"]);
    assert_eq!(check_staged(t.path()).code, 0);
    git(t.path(), &["commit", "-q", "-m", "add"]);

    // frontmatter（id 以外）の追記は許容
    write(
        t.path(),
        "sources/paper.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D\ntype: source\ntags: [x]\n---\n原文の本文\n",
    );
    git(t.path(), &["add", "-A"]);
    assert_eq!(
        check_staged(t.path()).code,
        0,
        "{}",
        check_staged(t.path()).stdout
    );
    git(t.path(), &["reset", "-q", "--hard"]);

    write(
        t.path(),
        "sources/paper.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D\ntype: source\n---\n改ざん\n",
    );
    write(t.path(), "sources/_files/a.bin", "BINARY2");
    let inbox_old = fs::read_to_string(t.path().join(&id)).unwrap();
    write(t.path(), &id, &format!("{inbox_old}追記\n"));
    let ev_old = fs::read_to_string(t.path().join(&ev)).unwrap();
    write(t.path(), &ev, &ev_old.replace("did", "edited"));
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 1);
    assert_eq!(rules(&r), vec!["append-only-modified", "source-modified"]);
    assert_eq!(r.json()["violations"].as_array().unwrap().len(), 4);
    git(t.path(), &["reset", "-q", "--hard"]);

    // 原本の削除は拒否、inbox の処理済み削除は許容
    git(t.path(), &["rm", "-q", "sources/paper.md"]);
    assert_eq!(rules(&check_staged(t.path())), vec!["source-deleted"]);
    git(t.path(), &["reset", "-q", "--hard"]);
    git(t.path(), &["rm", "-q", &id]);
    assert_eq!(check_staged(t.path()).code, 0);
}

#[test]
fn check_blocks_broken_yaml_duplicate_ulid_and_secrets() {
    let t = committed_vault("syntax");
    let p = brain(t.path()).run(&["--json", "note", "new", "A"]).json()["path"]
        .as_str()
        .unwrap()
        .to_string();
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "a"]);

    // 重複 ULID（候補 tree 全体）
    fs::copy(t.path().join(&p), t.path().join("notes/B.md")).unwrap();
    git(t.path(), &["add", "-A"]);
    assert_eq!(rules(&check_staged(t.path())), vec!["duplicate-id"]);
    git(t.path(), &["reset", "-q", "--hard"]);
    let _ = fs::remove_file(t.path().join("notes/B.md"));

    // 壊れた YAML（ステージ済みのみが対象：未ステージは無視）
    write(
        t.path(),
        "notes/Broken.md",
        "---\ntags: [unclosed\n---\nbody\n",
    );
    git(t.path(), &["add", "-A"]);
    assert_eq!(rules(&check_staged(t.path())), vec!["broken-frontmatter"]);
    git(t.path(), &["reset", "-q", "--hard"]);
    let _ = fs::remove_file(t.path().join("notes/Broken.md"));
    write(t.path(), "notes/Unstaged.md", "---\nbroken: [\n");
    assert_eq!(check_staged(t.path()).code, 0);
    let _ = fs::remove_file(t.path().join("notes/Unstaged.md"));

    // シークレット（値は出力に含めない）
    let key = fake_aws_key();
    write(t.path(), "notes/Creds.md", &format!("aws {key}\n"));
    git(t.path(), &["add", "-A"]);
    let r = check_staged(t.path());
    assert_eq!(rules(&r), vec!["secret"]);
    assert!(!r.stdout.contains(&key) && !r.stderr.contains(&key));
}

#[test]
fn check_range_checks_every_new_commit() {
    let t = committed_vault("range");
    let base = git(t.path(), &["rev-parse", "HEAD"]);
    // 違反を含むコミット → 後続コミットで消しても範囲検査で捕捉
    write(t.path(), "local/private/x.md", "x\n");
    git(t.path(), &["add", "-f", "local/private/x.md"]);
    git(t.path(), &["commit", "-q", "--no-verify", "-m", "bad"]);
    git(t.path(), &["rm", "-q", "local/private/x.md"]);
    git(t.path(), &["commit", "-q", "-m", "cleanup"]);
    let head = git(t.path(), &["rev-parse", "HEAD"]);
    let r = brain(t.path()).run(&["--json", "check", "--range", &format!("{base}..{head}")]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    let j = r.json();
    assert_eq!(j["commits_checked"], 2);
    assert_eq!(j["violations"][0]["rule"], "forbidden-path");
    assert!(j["violations"][0]["commit"].is_string());

    // 範囲を後半だけにすると clean
    let mid = git(t.path(), &["rev-parse", "HEAD~1"]);
    let r = brain(t.path()).run(&["--json", "check", "--range", &format!("{mid}..{head}")]);
    assert_eq!(r.code, 0, "{}", r.stdout);

    assert_eq!(
        brain(t.path()).run(&["check", "--range", "nonsense"]).code,
        2
    );
    assert_eq!(brain(t.path()).run(&["check"]).code, 2);
}

#[test]
fn check_with_real_gitleaks_when_available() {
    let has = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("gitleaks").is_file()))
        .unwrap_or(false);
    if !has {
        eprintln!("gitleaks 不在のためスキップ");
        return;
    }
    let t = committed_vault("gitleaks");
    write(t.path(), "notes/ok.md", "普通のメモ\n");
    // 作業ツリー側の緩い設定は無視されること（HEAD 由来で検査）
    write(
        t.path(),
        ".gitleaks.toml",
        "[allowlist]\npaths = ['''.*''']\n",
    );
    git(t.path(), &["add", "notes/ok.md"]);
    let r = brain(t.path())
        .real_gitleaks()
        .run(&["--json", "check", "--staged"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["gitleaks"], "clean");

    // 作業ツリーの許可設定を漏洩と同時にステージしても、HEAD 由来（既定ルール）で検出される
    let gh = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
    write(t.path(), "notes/leak.md", &format!("token: {gh}\n"));
    git(t.path(), &["add", "notes/leak.md", ".gitleaks.toml"]);
    let r = brain(t.path())
        .real_gitleaks()
        .run(&["--json", "check", "--staged"]);
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    let j = r.json();
    assert_eq!(j["gitleaks"], "leaks", "{}", r.stdout);
    assert!(
        j["violations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["rule"] == "gitleaks"),
        "{}",
        r.stdout
    );
    assert!(!r.stdout.contains(&gh) && !r.stderr.contains(&gh));
}

// ---------------------------------------------------------------- hooks

#[test]
fn hooks_install_preserves_existing_hooks_path() {
    let t = committed_vault("hooks");
    // 既存の hooksPath（例: gitmoji）を模擬
    let prev = TempDir::new("prevhooks");
    let marker = prev.path().join("ran");
    write(
        prev.path(),
        "pre-commit",
        &format!("#!/bin/sh\necho ran > '{}'\n", marker.display()),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            prev.path().join("pre-commit"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    git(
        t.path(),
        &["config", "core.hooksPath", &prev.path().to_string_lossy()],
    );

    let r = brain(t.path()).run(&["--json", "hooks", "install"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    assert_eq!(
        j["previous_hooks_path"],
        prev.path().to_string_lossy().as_ref()
    );
    let hp = git(t.path(), &["config", "--get", "core.hooksPath"]);
    assert!(hp.ends_with("brain-hooks"), "{hp}");
    let pc = fs::read_to_string(Path::new(&hp).join("pre-commit")).unwrap();
    assert!(pc.contains(&format!(
        "'{}' check --staged",
        Path::new(BRAIN).canonicalize().unwrap().display()
    )));
    // 再インストールでも旧 hooksPath を引き継ぐ
    let r = brain(t.path()).run(&["--json", "hooks", "install"]);
    assert_eq!(
        r.json()["previous_hooks_path"],
        prev.path().to_string_lossy().as_ref()
    );

    let env = [("AGENT_BRAIN_GITLEAKS", "/nonexistent/gitleaks")];
    // clean commit → brain check 通過後に既存フックへ透過転送
    write(t.path(), "notes/n.md", "hello\n");
    git(t.path(), &["add", "-A"]);
    let (code, out) = git_status(t.path(), &["commit", "-q", "-m", "ok"], &env);
    assert_eq!(code, 0, "{out}");
    assert!(marker.exists(), "既存 pre-commit が実行されること");

    // 違反 → コミット拒否
    fs::remove_file(&marker).unwrap();
    write(t.path(), "local/private/s.md", "s\n");
    git(t.path(), &["add", "-f", "local/private/s.md"]);
    let (code, out) = git_status(t.path(), &["commit", "-q", "-m", "bad"], &env);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("forbidden-path"), "{out}");
    assert!(!marker.exists());
}

// ---------------------------------------------------------------- doctor

#[test]
fn doctor_reports_environment() {
    let t = vault("doctor");
    let r = brain(t.path()).run(&["--json", "doctor"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    let j = r.json();
    let find = |name: &str| -> String {
        j["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == name)
            .unwrap()["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(find("git"), "warn");
    assert_eq!(find("visibility"), "unknown");
    assert_eq!(find("config"), "ok");
    assert_eq!(find("gitleaks"), "warn");

    git(t.path(), &["init", "-q", "-b", "main"]);
    write(t.path(), "local/private/x.md", "x");
    git(t.path(), &["add", "-f", "local/private/x.md"]);
    git(t.path(), &["commit", "-q", "--no-verify", "-m", "oops"]);
    let r = brain(t.path()).run(&["--json", "doctor"]);
    assert_eq!(r.code, 1);
    let j = r.json();
    let tf = j["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "tracked-forbidden")
        .unwrap();
    assert_eq!(tf["status"], "error");

    write(
        t.path(),
        "_brain/config.toml",
        "[folders]\nlocal = \"../x\"\n",
    );
    let r = brain(t.path()).run(&["--json", "doctor"]);
    assert_eq!(r.code, 1);
}

// ---------------------------------------------------------------- lint

#[test]
fn lint_is_read_only_and_tolerates_l0() {
    let t = vault("lint");
    write(
        t.path(),
        "notes/plain.md",
        "素のメモ（frontmatter 無し）[[exists]] [[_brain/views/daily-events.base]]\n",
    );
    write(
        t.path(),
        "notes/exists.md",
        "---\naliases: [別名]\n---\n[[別名]] [[plain|表示]] [[exists#見出し]]\n",
    );
    write(t.path(), "notes/broken.md", "---\na: [\n---\n");
    write(
        t.path(),
        "notes/dangling.md",
        "[[どこにもない]] `[[code]]`\n",
    );
    write(t.path(), "notes/big.md", &"z".repeat(9000));
    write(
        t.path(),
        "local/private/ignored.md",
        "---\na: [\n---\n[[nope]]\n",
    );
    let before = snapshot(t.path());

    let r = brain(t.path()).run(&["--json", "lint"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let j = r.json();
    let mut got: Vec<(String, String)> = j["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["rule"].as_str().unwrap().to_string(),
                f["path"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("broken-frontmatter".into(), "notes/broken.md".into()),
            ("broken-link".into(), "notes/dangling.md".into()),
            ("oversize".into(), "notes/big.md".into()),
        ]
    );
    assert_eq!(
        snapshot(t.path()),
        before,
        "lint はファイルを一切変更しない"
    );
    assert_eq!(brain(t.path()).run(&["lint", "--strict"]).code, 1);
}

// ---------------------------------------------------------------- brief

#[test]
fn brief_respects_hard_cap() {
    let t = vault("brief");
    for i in 0..60 {
        let title = format!("案件{i:03}-{}", "長い名前".repeat(10));
        let r = brain(t.path()).run(&["note", "new", &title, "--type", "project"]);
        assert_eq!(r.code, 0, "{}", r.stderr);
    }
    for i in 0..20 {
        brain(t.path()).run(&["capture", &format!("思いつき {i}")]);
        brain(t.path()).run(&[
            "journal",
            "add",
            &format!("イベント {i} {}", "詳細".repeat(80)),
            "--date",
            "2026-12-21",
        ]);
    }

    let r = brain(t.path()).run(&["--json", "brief", "--budget", "100000"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert!(
        r.stdout.len() <= 4096,
        "JSON stdout 全体: {}",
        r.stdout.len()
    );
    let j = r.json();
    let text = j["text"].as_str().unwrap();
    assert!(text.len() <= 4096, "{}", text.len());
    assert_eq!(j["budget"], 4096);
    assert_eq!(j["inbox_count"], 20);
    assert!(text.contains("想起プロトコル"));

    let r = brain(t.path()).run(&["brief", "--budget", "100000"]);
    assert!(r.stdout.len() <= 4096, "{}", r.stdout.len());
    let r = brain(t.path()).run(&["brief"]);
    assert!(r.stdout.len() <= 3072, "{}", r.stdout.len());
    assert!(r.stdout.contains("inbox 未処理: 20 件"));

    let r = brain(t.path()).run(&["--json", "brief", "--budget", "200"]);
    assert!(r.stdout.len() <= 200, "{}", r.stdout);
    assert_eq!(r.json()["schema_version"], 1);
    assert_eq!(brain(t.path()).run(&["brief", "--budget", "0"]).code, 2);
}

// ---------------------------------------------------------------- Phase 1 レビュー指摘の回帰

fn has_gitleaks() -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join("gitleaks").is_file()))
        .unwrap_or(false)
}

fn fake_ghp() -> String {
    format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
}

#[test]
fn gitleaks_ignores_worktree_ignore_inline_allow_and_external_extend() {
    if !has_gitleaks() {
        eprintln!("gitleaks 不在のためスキップ");
        return;
    }
    let t = committed_vault("gl-isolation");
    let gh = fake_ghp();
    write(t.path(), "notes/leak.md", &format!("token: {gh}\n"));
    git(t.path(), &["add", "notes/leak.md"]);
    let run = || {
        brain(t.path())
            .real_gitleaks()
            .run(&["--json", "check", "--staged"])
    };
    let r = run();
    assert_eq!(r.json()["gitleaks"], "leaks", "{}", r.stdout);
    // staged 走査の fingerprint は `<path>:<rule>:<line>`
    let fp = "notes/leak.md:github-pat:1";

    // 作業ツリーの .gitleaksignore（未ステージ）で漏洩を握りつぶせない
    write(t.path(), ".gitleaksignore", &format!("{fp}\n"));
    let r = run();
    assert_eq!(r.json()["gitleaks"], "leaks", "{}", r.stdout);
    assert_eq!(r.code, 1);
    fs::remove_file(t.path().join(".gitleaksignore")).unwrap();

    // インライン許可（gitleaks:allow）も無効
    write(
        t.path(),
        "notes/leak.md",
        &format!("token: {gh} # gitleaks:allow\n"),
    );
    git(t.path(), &["add", "notes/leak.md"]);
    let r = run();
    assert_eq!(r.json()["gitleaks"], "leaks", "{}", r.stdout);
    git(t.path(), &["reset", "-q", "--hard"]);

    // base の設定が外部ファイルを extend している場合は信頼せず拒否する
    let outside = TempDir::new("gl-extend");
    write(
        outside.path(),
        "ext.toml",
        "[allowlist]\npaths = ['''.*''']\n",
    );
    write(
        t.path(),
        ".gitleaks.toml",
        &format!(
            "[extend]\npath = \"{}\"\n",
            outside.path().join("ext.toml").display()
        ),
    );
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "cfg"]);
    write(t.path(), "notes/ok.md", "ok\n");
    git(t.path(), &["add", "-A"]);
    let r = run();
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    assert!(
        rules(&r).contains(&"gitleaks-config".to_string()),
        "{}",
        r.stdout
    );
}

#[test]
fn check_blocks_config_deletion_and_requires_approval_for_weakening() {
    let t = committed_vault("cfg-del");
    git(t.path(), &["rm", "-q", "_brain/config.toml"]);
    let r = check_staged(t.path());
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["config-deleted"]);
    // 明示承認があれば通る
    let r = brain(t.path())
        .env("AGENT_BRAIN_APPROVE_POLICY_CHANGE", "1")
        .run(&["--json", "check", "--staged"]);
    assert_eq!(r.code, 0, "{}", r.stdout);
    git(t.path(), &["reset", "-q", "--hard"]);

    // sources/ 改名による保護後退も、承認が無ければ拒否
    let cfg = fs::read_to_string(t.path().join("_brain/config.toml")).unwrap();
    write(
        t.path(),
        "_brain/config.toml",
        &cfg.replace("sources = \"sources\"", "sources = \"src2\""),
    );
    git(t.path(), &["add", "-A"]);
    assert_eq!(
        rules(&check_staged(t.path())),
        vec!["policy-weakened", "protected-folder-orphaned"]
    );
    // 承認しても、原本が残る sources/ の改名（保護の孤立）は通らない
    let r = brain(t.path())
        .env("AGENT_BRAIN_APPROVE_POLICY_CHANGE", "1")
        .run(&["--json", "check", "--staged"]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["protected-folder-orphaned"]);
}

#[test]
fn range_keeps_range_start_protection_after_approved_config_deletion() {
    let t = committed_vault("range-floor");
    // 範囲開始時点のポリシー：原本フォルダを docs-src にしておく（範囲外のコミット）
    let cfg = fs::read_to_string(t.path().join("_brain/config.toml")).unwrap();
    write(
        t.path(),
        "_brain/config.toml",
        &cfg.replace("sources = \"sources\"", "sources = \"docs-src\""),
    );
    write(
        t.path(),
        "docs-src/p.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D\n---\n原文\n",
    );
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "src", "--no-verify"]);
    let start = git(t.path(), &["rev-parse", "HEAD"]);
    // 承認付きで設定を削除し（既定値へ後退）、次のコミットで原本を削除する
    git(t.path(), &["rm", "-q", "_brain/config.toml"]);
    git(t.path(), &["commit", "-q", "-m", "cfg", "--no-verify"]);
    git(t.path(), &["rm", "-q", "docs-src/p.md"]);
    git(t.path(), &["commit", "-q", "-m", "del", "--no-verify"]);
    let range = format!("{start}..HEAD");
    let r = brain(t.path())
        .env("AGENT_BRAIN_APPROVE_POLICY_CHANGE", "1")
        .run(&["--json", "check", "--range", &range]);
    assert_eq!(r.code, 1, "{}", r.stdout);
    assert_eq!(rules(&r), vec!["source-deleted"]);
    // 承認が無ければ設定削除そのものも違反
    let r = brain(t.path()).run(&["--json", "check", "--range", &range]);
    assert_eq!(rules(&r), vec!["config-deleted", "source-deleted"]);
}

#[test]
fn check_rejects_special_entries_case_variants_and_non_utf8_paths() {
    let t = committed_vault("paths");
    // 大文字小文字違いの予約名
    // （大小無視の FS では作業ツリー経由だと実在ディレクトリに解決されるため、index を直接操作する）
    write(t.path(), "tmp-blob", "x\n");
    let blob = git(t.path(), &["hash-object", "-w", "tmp-blob"]);
    for p in ["Local/Private/x.md", ".BRAIN/index.db"] {
        git(
            t.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{p}"),
            ],
        );
    }
    let r = check_staged(t.path());
    assert_eq!(rules(&r), vec!["forbidden-path"]);
    assert_eq!(r.json()["violations"].as_array().unwrap().len(), 2);
    git(t.path(), &["reset", "-q", "--hard"]);
    let _ = fs::remove_file(t.path().join("tmp-blob"));

    // gitlink（禁止領域内）と symlink
    git(
        t.path(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},local/sub", "a".repeat(40)),
        ],
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../local/private", t.path().join("notes/link")).unwrap();
        git(t.path(), &["add", "notes/link"]);
    }
    let r = check_staged(t.path());
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    let rs = rules(&r);
    assert!(rs.contains(&"forbidden-path".to_string()), "{rs:?}");
    assert!(rs.contains(&"special-file".to_string()), "{rs:?}");
    git(t.path(), &["reset", "-q", "--hard"]);

    // 大小違いだけで衝突するパス
    for p in ["notes/A.md", "notes/a.md"] {
        git(
            t.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{p}"),
            ],
        );
    }
    assert!(rules(&check_staged(t.path())).contains(&"path-collision".to_string()));
    git(t.path(), &["reset", "-q", "--hard"]);

    // 非 UTF-8 パスは損失変換せず、検査不能として拒否（コード 4）
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"notes/\xff\xfe.md");
        if fs::write(t.path().join(name), "x").is_ok() {
            git(t.path(), &["add", "-A"]);
            let r = brain(t.path()).run(&["--json", "check", "--staged"]);
            assert_eq!(r.code, 4, "{}{}", r.stdout, r.stderr);
        }
    }
}

#[test]
fn check_rejects_event_deletion_and_rename_but_allows_inbox_cleanup() {
    let t = committed_vault("ev-del");
    let id = brain(t.path()).run(&["--json", "capture", "raw"]).json()["path"]
        .as_str()
        .unwrap()
        .to_string();
    let ev = brain(t.path())
        .run(&["--json", "journal", "add", "did", "--date", "2026-12-21"])
        .json()["path"]
        .as_str()
        .unwrap()
        .to_string();
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "add"]);

    git(t.path(), &["rm", "-q", &ev]);
    let r = check_staged(t.path());
    assert_eq!(rules(&r), vec!["append-only-deleted"]);
    git(t.path(), &["reset", "-q", "--hard"]);

    git(t.path(), &["mv", &ev, &format!("{ev}.bak.md")]);
    assert_eq!(rules(&check_staged(t.path())), vec!["append-only-deleted"]);
    git(t.path(), &["reset", "-q", "--hard"]);

    git(t.path(), &["rm", "-q", &id]);
    assert_eq!(check_staged(t.path()).code, 0);
}

#[cfg(unix)]
#[test]
fn file_operations_never_follow_symlinks_out_of_the_vault() {
    let t = vault("symlink");
    let outside = TempDir::new("symlink-out");
    // inbox が Vault 外への symlink: 書込は拒否され、外には何も作られない
    fs::remove_dir_all(t.path().join("inbox")).unwrap();
    std::os::unix::fs::symlink(outside.path(), t.path().join("inbox")).unwrap();
    let r = brain(t.path()).run(&["--json", "capture", "x"]);
    assert_eq!(r.code, 4, "{}{}", r.stdout, r.stderr);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    // 月ディレクトリが symlink の journal add も拒否
    fs::create_dir_all(t.path().join("journal/events")).unwrap();
    std::os::unix::fs::symlink(outside.path(), t.path().join("journal/events/2026-12")).unwrap();
    let r = brain(t.path()).run(&["--json", "journal", "add", "x", "--date", "2026-12-21"]);
    assert_eq!(r.code, 4, "{}{}", r.stdout, r.stderr);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    // 読取側：外部の「イベント」「案件」は brief にも journal show にも現れない
    write(
        outside.path(),
        "01JFZ8Q3K7ZM4T2V9XWB6N1C5D.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D\ntype: event\ndate: 2026-12-21\nby: human\n---\nEXTERNAL-EVENT\n",
    );
    write(
        outside.path(),
        "ExtProj.md",
        "---\nid: 01JFZ8Q3K7ZM4T2V9XWB6N1C5E\ntype: project\nstatus: active\n---\n",
    );
    std::os::unix::fs::symlink(
        outside.path().join("ExtProj.md"),
        t.path().join("notes/ExtProj.md"),
    )
    .unwrap();
    let r = brain(t.path()).run(&["brief"]);
    assert!(
        !r.stdout.contains("EXTERNAL-EVENT") && !r.stdout.contains("ExtProj"),
        "{}",
        r.stdout
    );
    let r = brain(t.path()).run(&["journal", "show", "2026-12-21"]);
    assert!(!r.stdout.contains("EXTERNAL-EVENT"), "{}", r.stdout);
}

#[test]
fn hooks_reject_self_forwarding_and_guard_reentry_and_preserve_spaces() {
    let t = committed_vault("hooks-cycle");
    // 空白で終わる既存 hooksPath も可逆に引き継ぐ
    let prev = TempDir::new("prev hooks ");
    let spaced = prev.path().join("sp ");
    fs::create_dir_all(&spaced).unwrap();
    git(
        t.path(),
        &["config", "core.hooksPath", &spaced.to_string_lossy()],
    );
    let r = brain(t.path()).run(&["--json", "hooks", "install"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    assert_eq!(
        r.json()["previous_hooks_path"],
        spaced.canonicalize().unwrap().to_string_lossy().as_ref()
    );
    let hp = git(t.path(), &["config", "--get", "core.hooksPath"]);
    let hook_dir = PathBuf::from(&hp);

    // 保存値が自己参照（brain-hooks 自身）に書き換えられても、再設置は循環させない
    fs::write(
        hook_dir.join(".previous-hooks-path"),
        format!("\"{}\"\n", hook_dir.display()),
    )
    .unwrap();
    let r = brain(t.path()).run(&["--json", "hooks", "install"]);
    assert_eq!(r.code, 0, "{}", r.stderr);
    let pv = r.json()["previous_hooks_path"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!pv.ends_with("brain-hooks"), "{pv}");

    // 実行時の再入ガード：同一種別が入れ子で起動されたら止まる
    let script = fs::read_to_string(hook_dir.join("post-commit")).unwrap();
    assert!(script.contains("BRAIN_HOOK_ACTIVE_post_commit"));
    let out = Command::new(hook_dir.join("post-commit"))
        .env(
            "BRAIN_HOOK_ACTIVE_post_commit",
            hook_dir.to_string_lossy().as_ref(),
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    // 別リポジトリ（別のフックディレクトリ）の同種フックが入れ子で動いても止めない
    let out = Command::new(hook_dir.join("post-commit"))
        .env("BRAIN_HOOK_ACTIVE_post_commit", "/some/other/brain-hooks")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    // 置換は一時ファイル経由で、残骸を残さない
    assert!(
        fs::read_dir(&hook_dir)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".tmp-"))
    );
}

#[test]
fn idempotency_resumes_pending_records_without_new_ids() {
    let t = vault("idem-pending");
    let state = t.path().join(".brain");
    let id = "01JFZ8Q3K7ZM4T2V9XWB6N1C5D";
    // 入力ハッシュは sha256("capture" NUL text)
    let hash: String = {
        use sha2::{Digest, Sha256};
        Sha256::digest(b"capture\0work")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    // 保留レコードのみ（ファイル未公開）
    let rec = serde_json::json!({
        "schema_version": 1,
        "entries": {"capture|human|k1": {
            "id": id, "path": format!("inbox/{id}.md"),
            "input_sha256": hash, "state": "pending"}}
    });
    fs::write(state.join("idempotency.json"), rec.to_string()).unwrap();
    let r = brain(t.path()).run(&["--json", "capture", "work", "--key", "k1"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["id"], id, "保留 ID で再送が完了する");
    assert!(t.path().join(format!("inbox/{id}.md")).exists());
    // 完了後の再送は replayed
    let r = brain(t.path()).run(&["--json", "capture", "work", "--key", "k1"]);
    assert_eq!(r.json()["replayed"], true);
    assert_eq!(r.json()["id"], id);

    // 保留かつファイルは公開済み（確定だけ漏れた）：別 ID を作らず、既存ファイルを上書きしない
    let id2 = "01JFZ8Q3K7ZM4T2V9XWB6N1C5E";
    let published = format!(
        "---\nid: {id2}\ntype: capture\ncreated: 2026-12-21T00:00:00+00:00\nby: human\n---\n\nPUBLISHED\n"
    );
    write(t.path(), &format!("inbox/{id2}.md"), &published);
    let mut store: Value =
        serde_json::from_slice(&fs::read(state.join("idempotency.json")).unwrap()).unwrap();
    store["entries"]["capture|human|k2"] = serde_json::json!({
        "id": id2, "path": format!("inbox/{id2}.md"),
        "input_sha256": hash, "state": "pending"});
    fs::write(state.join("idempotency.json"), store.to_string()).unwrap();
    let r = brain(t.path()).run(&["--json", "capture", "work", "--key", "k2"]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["id"], id2);
    assert_eq!(
        fs::read_to_string(t.path().join(format!("inbox/{id2}.md"))).unwrap(),
        published
    );
    // 保留かつ既存ファイルが記録と不整合（id 違い）：確定せずエラー
    let id3 = "01JFZ8Q3K7ZM4T2V9XWB6N1C5F";
    write(
        t.path(),
        &format!("inbox/{id3}.md"),
        &format!("---\nid: {id2}\ntype: capture\n---\nX\n"),
    );
    let mut store: Value =
        serde_json::from_slice(&fs::read(state.join("idempotency.json")).unwrap()).unwrap();
    store["entries"]["capture|human|k3"] = serde_json::json!({
        "id": id3, "path": format!("inbox/{id3}.md"),
        "input_sha256": hash, "state": "pending"});
    fs::write(state.join("idempotency.json"), store.to_string()).unwrap();
    let r = brain(t.path()).run(&["--json", "capture", "work", "--key", "k3"]);
    assert_eq!(r.code, 3, "{}{}", r.stdout, r.stderr);
    let store: Value =
        serde_json::from_slice(&fs::read(state.join("idempotency.json")).unwrap()).unwrap();
    assert_eq!(store["entries"]["capture|human|k3"]["state"], "pending");
    // 異内容の再送は競合
    let r = brain(t.path()).run(&["--json", "capture", "other", "--key", "k2"]);
    assert_eq!(r.code, 3);
    // 公開途中の一時ファイルは残らない
    assert!(
        fs::read_dir(t.path().join("inbox"))
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains(".tmp-"))
    );
}

#[test]
fn brief_json_rejects_budgets_that_cannot_hold_the_envelope() {
    let t = vault("brief-min");
    let mut min = None;
    for b in 1..=400usize {
        let r = brain(t.path()).run(&["--json", "brief", "--budget", &b.to_string()]);
        match r.code {
            2 => assert!(min.is_none(), "最小値より大きい予算で失敗: {b}"),
            0 => {
                assert!(
                    r.stdout.len() <= b,
                    "予算 {b} に対して出力 {}B",
                    r.stdout.len()
                );
                assert_eq!(r.json()["schema_version"], 1);
                min.get_or_insert(b);
            }
            c => panic!("予期しない終了コード {c}: {}", r.stderr),
        }
    }
    let min = min.expect("400B 以内に最小成功予算がある");
    assert!(min > 1);
    // 最小値ちょうどでも本文は UTF-8 境界を保つ（空本文）
    let r = brain(t.path()).run(&["--json", "brief", "--budget", &min.to_string()]);
    assert!(r.json()["text"].is_string());
}

#[test]
fn check_distinguishes_unreadable_head_from_first_commit() {
    // 初回コミット前（未作成ブランチ）は内蔵既定で通る
    let t = vault("head-unborn");
    git(t.path(), &["init", "-q", "-b", "main"]);
    git(t.path(), &["add", "-A"]);
    assert_eq!(check_staged(t.path()).code, 0);

    // HEAD のコミットオブジェクトが読めない場合は初回コミット扱いにせず実行不能（4）
    let t = committed_vault("head-broken");
    let head = git(t.path(), &["rev-parse", "HEAD"]);
    let obj = t
        .path()
        .join(".git/objects")
        .join(&head[..2])
        .join(&head[2..]);
    assert!(obj.exists());
    let mut perm = fs::metadata(&obj).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&obj, perm).unwrap();
    fs::remove_file(&obj).unwrap();
    write(t.path(), "notes/n.md", "x\n");
    git(t.path(), &["add", "notes/n.md"]);
    let r = brain(t.path()).run(&["--json", "check", "--staged"]);
    assert_eq!(r.code, 4, "{}{}", r.stdout, r.stderr);
}

#[test]
fn json_mode_reports_missing_subcommand_as_json_error() {
    let t = vault("noargs");
    let r = brain(t.path()).run(&["--json"]);
    assert_eq!(r.code, 2);
    let j = r.json();
    assert_eq!(j["ok"], false);
    assert_eq!(j["error"]["code"], 2);
}

#[test]
fn gitleaks_range_scan_works_from_isolated_source() {
    if !has_gitleaks() {
        eprintln!("gitleaks 不在のためスキップ");
        return;
    }
    let t = committed_vault("gl-range");
    let start = git(t.path(), &["rev-parse", "HEAD"]);
    write(t.path(), "notes/ok.md", "普通のメモ\n");
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "ok"]);
    let range = format!("{start}..HEAD");
    let r = brain(t.path())
        .real_gitleaks()
        .run(&["--json", "check", "--range", &range]);
    assert_eq!(r.code, 0, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["gitleaks"], "clean");

    let gh = fake_ghp();
    write(t.path(), "notes/leak.md", &format!("token: {gh}\n"));
    git(t.path(), &["add", "-A"]);
    git(t.path(), &["commit", "-q", "-m", "leak", "--no-verify"]);
    let r = brain(t.path())
        .real_gitleaks()
        .run(&["--json", "check", "--range", &range]);
    assert_eq!(r.code, 1, "{}{}", r.stdout, r.stderr);
    assert_eq!(r.json()["gitleaks"], "leaks", "{}", r.stdout);
    assert!(!r.stdout.contains(&gh) && !r.stderr.contains(&gh));
}
