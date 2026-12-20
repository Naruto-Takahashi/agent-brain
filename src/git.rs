//! `git` CLI への薄いラッパ（tree 一覧・blob 読み取り）。

use crate::check::{Entry, Tree};
use crate::error::{AppError, AppResult};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

pub fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir);
    c
}

/// git を実行し stdout を返す。失敗時は `None`。
pub fn output(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = git(dir).args(args).stderr(Stdio::null()).output().ok()?;
    out.status.success().then_some(out.stdout)
}

pub fn output_str(dir: &Path, args: &[&str]) -> Option<String> {
    output(dir, args).map(|b| String::from_utf8_lossy(&b).trim().to_string())
}

/// 実行必須の git 呼び出し。失敗は実行不能（4）。
pub fn must(dir: &Path, args: &[&str]) -> AppResult<Vec<u8>> {
    let out = git(dir)
        .args(args)
        .output()
        .map_err(|e| AppError::runtime(format!("git を実行できません: {e}")))?;
    if !out.status.success() {
        return Err(AppError::runtime(format!(
            "git {} が失敗: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

pub fn toplevel(dir: &Path) -> Option<PathBuf> {
    output_str(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

pub fn common_dir(dir: &Path) -> AppResult<PathBuf> {
    let s = String::from_utf8_lossy(&must(dir, &["rev-parse", "--git-common-dir"])?)
        .trim()
        .to_string();
    let p = PathBuf::from(s);
    Ok(if p.is_absolute() { p } else { dir.join(p) })
}

/// コミットの OID。存在しなければ `None`。
pub fn resolve_commit(dir: &Path, rev: &str) -> Option<String> {
    output_str(
        dir,
        &["rev-parse", "--verify", "-q", &format!("{rev}^{{commit}}")],
    )
}

/// `HEAD` のコミット。未作成ブランチ（初回コミット前）だけを `Ok(None)` とし、
/// 破損・読取不能などそれ以外の解決失敗は実行不能（4）にする。
pub fn head_commit(dir: &Path) -> AppResult<Option<String>> {
    if let Some(c) = resolve_commit(dir, "HEAD") {
        return Ok(Some(c));
    }
    // HEAD が（未作成の）ブランチを指しているときだけ「初回コミット前」と判定する。
    if let Some(r) = output_str(dir, &["symbolic-ref", "-q", "HEAD"]) {
        let missing = git(dir)
            .args(["show-ref", "--verify", "-q", &r])
            .stderr(Stdio::null())
            .status()
            .map_err(|e| AppError::runtime(format!("git を実行できません: {e}")))?
            .code()
            == Some(1);
        if missing {
            return Ok(None);
        }
    }
    Err(AppError::runtime(
        "HEAD を解決できません（リポジトリが破損している可能性があります）",
    ))
}

/// コミットの第1親。ルートコミットだけが `Ok(None)`、読取失敗は実行不能（4）。
pub fn first_parent(dir: &Path, commit: &str) -> AppResult<Option<String>> {
    let raw = must(dir, &["rev-list", "--parents", "-n", "1", commit])?;
    let line = String::from_utf8_lossy(&raw);
    let mut it = line.split_whitespace();
    if it.next() != Some(commit) {
        return Err(AppError::runtime(format!("コミットを読めません: {commit}")));
    }
    Ok(it.next().map(str::to_string))
}

/// `core.hooksPath` 等の設定値。末尾の改行 1 つだけを除き、空白は保持する。
pub fn config_get(dir: &Path, key: &str) -> Option<String> {
    let mut raw = output(dir, &["config", "--get", key])?;
    if raw.last() == Some(&b'\n') {
        raw.pop();
    }
    String::from_utf8(raw).ok()
}

/// Git が出力する生パス（バイト列）を UTF-8 に。解釈不能なパスは拒否する
/// （損失変換で別パスと同一キーに潰れ、禁止領域の検査を迂回されるため）。
fn utf8_path(raw: &[u8]) -> AppResult<String> {
    std::str::from_utf8(raw).map(str::to_string).map_err(|_| {
        AppError::runtime(format!(
            "UTF-8 として解釈できないパスがあるため検査できません: {}",
            String::from_utf8_lossy(raw)
        ))
    })
}

/// `git ls-tree -r -z <rev>` を Tree に（gitlink・symlink を含む全エントリ）。
pub fn tree_of(dir: &Path, rev: &str) -> AppResult<Tree> {
    let raw = must(dir, &["ls-tree", "-r", "-z", "--full-tree", rev])?;
    let mut tree = Tree::new();
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let bad = || AppError::runtime("git ls-tree の出力を解釈できません");
        let tab = rec.iter().position(|&b| b == b'\t').ok_or_else(bad)?;
        let meta = std::str::from_utf8(&rec[..tab]).map_err(|_| bad())?;
        let mut it = meta.split_whitespace();
        let (Some(mode), Some(_kind), Some(oid)) = (it.next(), it.next(), it.next()) else {
            return Err(bad());
        };
        tree.insert(
            utf8_path(&rec[tab + 1..])?,
            Entry {
                mode: mode.to_string(),
                oid: oid.to_string(),
            },
        );
    }
    Ok(tree)
}

/// ステージ済み index を Tree に。未マージ（stage≠0）があれば実行不能。
pub fn index_tree(dir: &Path) -> AppResult<Tree> {
    let raw = must(dir, &["ls-files", "-s", "-z"])?;
    let mut tree = Tree::new();
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let bad = || AppError::runtime("git ls-files の出力を解釈できません");
        let tab = rec.iter().position(|&b| b == b'\t').ok_or_else(bad)?;
        let meta = std::str::from_utf8(&rec[..tab]).map_err(|_| bad())?;
        let parts: Vec<&str> = meta.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(bad());
        }
        let path = utf8_path(&rec[tab + 1..])?;
        if parts[2] != "0" {
            return Err(AppError::runtime(format!(
                "未マージのパスがあります: {path}"
            )));
        }
        tree.insert(
            path,
            Entry {
                mode: parts[0].to_string(),
                oid: parts[1].to_string(),
            },
        );
    }
    Ok(tree)
}

/// blob 内容の供給源（純粋関数 `check` の依存を抽象化）。
pub trait BlobSource {
    fn read(&mut self, oid: &str) -> AppResult<Vec<u8>>;
}

/// `git cat-file --batch` を常駐させる BlobSource。
pub struct CatFile {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    cache: HashMap<String, Vec<u8>>,
}

impl CatFile {
    pub fn spawn(dir: &Path) -> AppResult<Self> {
        let mut child = git(dir)
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| AppError::runtime(format!("git cat-file を起動できません: {e}")))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        Ok(Self {
            child,
            stdin,
            stdout,
            cache: HashMap::new(),
        })
    }
}

impl BlobSource for CatFile {
    fn read(&mut self, oid: &str) -> AppResult<Vec<u8>> {
        if let Some(b) = self.cache.get(oid) {
            return Ok(b.clone());
        }
        writeln!(self.stdin, "{oid}")?;
        self.stdin.flush()?;
        let mut header = String::new();
        self.stdout.read_line(&mut header)?;
        let parts: Vec<&str> = header.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(AppError::runtime(format!(
                "blob を読めません: {oid} ({})",
                header.trim()
            )));
        }
        let size: usize = parts[2]
            .parse()
            .map_err(|_| AppError::runtime("cat-file の応答が不正です"))?;
        let mut buf = vec![0u8; size];
        self.stdout.read_exact(&mut buf)?;
        let mut nl = [0u8; 1];
        self.stdout.read_exact(&mut nl)?;
        self.cache.insert(oid.to_string(), buf.clone());
        Ok(buf)
    }
}

impl Drop for CatFile {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// メモリ上の BlobSource（テスト用）。
#[cfg(test)]
#[derive(Default)]
pub struct MemBlobs(pub HashMap<String, Vec<u8>>);

#[cfg(test)]
impl BlobSource for MemBlobs {
    fn read(&mut self, oid: &str) -> AppResult<Vec<u8>> {
        self.0
            .get(oid)
            .cloned()
            .ok_or_else(|| AppError::runtime(format!("blob が無い: {oid}")))
    }
}
