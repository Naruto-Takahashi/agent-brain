//! Vault の解決と共通ファイル操作。

use crate::config::{CONFIG_PATH, Config};
use crate::error::{AppError, AppResult};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const VAULT_ENV: &str = "AGENT_BRAIN_VAULT";
/// 書き手の既定値（`--by` 省略時）。
pub const BY_ENV: &str = "AGENT_BRAIN_BY";
/// 旧名（後方互換。`AGENT_BRAIN_BY` が優先）。
pub const ACTOR_ENV: &str = "AGENT_BRAIN_ACTOR";
/// `--by`・環境変数のいずれも無いときの来歴。人間と誤認させないため `human` にはしない。
pub const UNKNOWN_ACTOR: &str = "unknown";

#[derive(Debug, Clone)]
pub struct Vault {
    pub root: PathBuf,
    pub config: Config,
}

impl Vault {
    /// `--vault` → カレントから上位探索 → `AGENT_BRAIN_VAULT` の順で解決する。
    pub fn resolve(explicit: Option<&Path>) -> AppResult<Self> {
        let root = resolve_root(explicit)?;
        Self::open(&root)
    }

    pub fn open(root: &Path) -> AppResult<Self> {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let cfg_path = root.join(CONFIG_PATH);
        ensure_no_symlink(&root, &cfg_path)?;
        let text = fs::read_to_string(&cfg_path)
            .map_err(|e| AppError::config(format!("{} を読めません: {e}", cfg_path.display())))?;
        let config = Config::parse(&text)?;
        Ok(Self { root, config })
    }

    /// Vault 内パスの途中・末尾に symlink が無いことを確認する（役割境界の保護）。
    pub fn check_path(&self, path: &Path) -> AppResult<()> {
        ensure_no_symlink(&self.root, path)
    }

    /// symlink を辿らずにファイルを読む。symlink 経由・読取不能は `None`。
    pub fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.check_path(path).ok()?;
        fs::read(path).ok()
    }

    /// symlink を辿らずにディレクトリ直下を列挙する（symlink のエントリは除外）。
    pub fn list_dir(&self, dir: &Path) -> Vec<fs::DirEntry> {
        if self.check_path(dir).is_err() {
            return Vec::new();
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return Vec::new();
        };
        rd.flatten()
            .filter(|e| e.file_type().is_ok_and(|t| !t.is_symlink()))
            .collect()
    }

    /// Create-only 書き込み（symlink を辿らず、原子的に公開する）。既存なら `Conflict`。
    pub fn create_new(&self, path: &Path, content: &[u8]) -> AppResult<()> {
        if let Some(parent) = path.parent() {
            self.create_dir_all(parent)?;
        }
        publish_new(path, content)
    }

    /// 新しい ULID で Create-only ファイルを作成する（衝突時は再生成）。
    pub fn create_with_ulid(
        &self,
        dir: &Path,
        render: impl Fn(&str) -> String,
    ) -> AppResult<(String, PathBuf)> {
        for _ in 0..8 {
            let id = ulid::Ulid::new().to_string();
            let path = dir.join(format!("{id}.md"));
            match self.create_new(&path, render(&id).as_bytes()) {
                Ok(()) => return Ok((id, path)),
                Err(e) if e.kind == crate::error::Kind::Conflict => continue,
                Err(e) => return Err(e),
            }
        }
        Err(AppError::runtime("ULID の生成に繰り返し失敗しました"))
    }

    /// Vault 内のディレクトリを 1 階層ずつ symlink 検査しながら作成する。
    pub fn create_dir_all(&self, dir: &Path) -> AppResult<()> {
        let rel = dir
            .strip_prefix(&self.root)
            .map_err(|_| AppError::runtime(format!("Vault 外のパスです: {}", dir.display())))?;
        let mut cur = self.root.clone();
        for comp in rel.components() {
            cur.push(comp);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Err(symlink_error(&cur)),
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(AppError::conflict(format!(
                        "ディレクトリではありません: {}",
                        cur.display()
                    )));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&cur)
                    .or_else(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            Ok(())
                        } else {
                            Err(e)
                        }
                    })?,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    pub fn inbox_dir(&self) -> PathBuf {
        self.path(&self.config.folders.inbox)
    }
    pub fn journal_dir(&self) -> PathBuf {
        self.path(&self.config.folders.journal)
    }
    pub fn events_dir(&self) -> PathBuf {
        self.path(&self.config.folders.events())
    }
    /// 新規ノートの既定の作成先（`folders.notes` の先頭）。`primary_notes_dir` の別名。
    pub fn notes_dir(&self) -> PathBuf {
        self.primary_notes_dir()
    }
    pub fn primary_notes_dir(&self) -> PathBuf {
        self.path(self.config.folders.notes.primary())
    }
    /// `folders.notes` の全要素（設定順）。
    pub fn notes_dirs(&self) -> Vec<PathBuf> {
        self.config
            .folders
            .notes
            .all()
            .iter()
            .map(|d| self.path(d))
            .collect()
    }

    /// `dir` 配下の `.md` を再帰列挙する（symlink 不追従、ドット始まり・禁止領域は除外、パス順）。
    pub fn walk_md(&self, dir: &Path) -> Vec<PathBuf> {
        if self.check_path(dir).is_err() || !dir.is_dir() {
            return Vec::new();
        }
        let mut out: Vec<PathBuf> = walkdir::WalkDir::new(dir)
            .follow_links(false)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || (!e.file_name().to_string_lossy().starts_with('.')
                        && self.role_of(&self.rel(e.path())) != Role::Forbidden)
            })
            .flatten()
            .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "md"))
            .map(|e| e.into_path())
            .collect();
        out.sort();
        out
    }

    /// `folders.notes` 全要素配下の `.md`（再帰、パス順・重複なし）。
    pub fn notes_md_files(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .notes_dirs()
            .iter()
            .flat_map(|d| self.walk_md(d))
            .collect();
        out.sort();
        out.dedup();
        out
    }
    pub fn state_dir(&self) -> PathBuf {
        self.path(".brain")
    }

    /// Vault 相対パス（`/` 区切り）。
    pub fn rel(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

fn has_config(dir: &Path) -> bool {
    dir.join(CONFIG_PATH).is_file()
}

fn symlink_error(p: &Path) -> AppError {
    AppError::runtime(format!(
        "symlink 経由の操作は拒否します（Vault の役割境界を越えるため）: {}",
        p.display()
    ))
}

/// `root` 配下の `path` の各成分（`root` 自身を除く）が symlink でないことを確認する。
pub fn ensure_no_symlink(root: &Path, path: &Path) -> AppResult<()> {
    let Ok(rel) = path.strip_prefix(root) else {
        return Err(AppError::runtime(format!(
            "Vault 外のパスです: {}",
            path.display()
        )));
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => return Err(symlink_error(&cur)),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn tmp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        ulid::Ulid::new()
    ))
}

/// 同一ディレクトリの一時ファイルへ書いてから `rename` で原子的に置換する。
/// 書込途中の内容が公開されることはない。`mode` は Unix のみ。
pub fn atomic_write(path: &Path, content: &[u8], mode: Option<u32>) -> AppResult<()> {
    let tmp = tmp_sibling(path);
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(m))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        fs::rename(&tmp, path)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(res?)
}

/// 完成済みの内容を、既存ファイルを上書きせずに原子的に公開する（一時ファイル＋ `hard_link`）。
/// 既存なら `Conflict`。途中で失敗しても部分ファイルは公開されない。
pub fn publish_new(path: &Path, content: &[u8]) -> AppResult<()> {
    let tmp = tmp_sibling(path);
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        fs::hard_link(&tmp, path)
    })();
    let _ = fs::remove_file(&tmp);
    res.map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::conflict(format!("既に存在します: {}", path.display()))
        } else {
            AppError::from(e)
        }
    })
}

pub fn resolve_root(explicit: Option<&Path>) -> AppResult<PathBuf> {
    if let Some(p) = explicit {
        if !has_config(p) {
            return Err(AppError::config(format!(
                "--vault {} に {CONFIG_PATH} がありません（brain init で初期化）",
                p.display()
            )));
        }
        return Ok(p.to_path_buf());
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur: Option<&Path> = Some(cwd.as_path());
        while let Some(d) = cur {
            if has_config(d) {
                return Ok(d.to_path_buf());
            }
            cur = d.parent();
        }
    }
    if let Some(v) = std::env::var_os(VAULT_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        if has_config(&p) {
            return Ok(p);
        }
        return Err(AppError::config(format!(
            "{VAULT_ENV}={} に {CONFIG_PATH} がありません",
            p.display()
        )));
    }
    Err(AppError::config(format!(
        "Vault が見つかりません（--vault 指定、上位ディレクトリの {CONFIG_PATH}、{VAULT_ENV} のいずれも無し）"
    )))
}

/// `by` の解決と検証：`--by` → `AGENT_BRAIN_BY` → `AGENT_BRAIN_ACTOR`（旧名）→ `unknown`。
/// 値は `human` | `agent:<name>` | `bot:<name>` | `unknown`（`human` は明示時のみ）。
pub fn resolve_actor(by: Option<&str>) -> AppResult<String> {
    let env = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
    let actor = by
        .map(str::to_string)
        .or_else(|| env(BY_ENV))
        .or_else(|| env(ACTOR_ENV))
        .unwrap_or_else(|| UNKNOWN_ACTOR.to_string());
    let valid_name = |n: &str| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let ok = actor == "human"
        || actor == UNKNOWN_ACTOR
        || actor
            .strip_prefix("agent:")
            .or_else(|| actor.strip_prefix("bot:"))
            .is_some_and(valid_name);
    if !ok {
        return Err(AppError::config(format!(
            "--by の値が不正です: {actor:?}（human | agent:<name> | bot:<name> | unknown）"
        )));
    }
    Ok(actor)
}

/// 本文テキストを引数または stdin（`-` / 省略時）から取得する。
pub fn read_text_arg(text: &[String]) -> AppResult<String> {
    let joined = text.join(" ");
    let s = if joined.is_empty() || joined == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| AppError::runtime(format!("stdin を読めません: {e}")))?;
        buf
    } else {
        joined
    };
    let trimmed = s.trim_end_matches(['\n', '\r']).to_string();
    if trimmed.trim().is_empty() {
        return Err(AppError::config("本文が空です"));
    }
    Ok(trimmed)
}

/// 現在時刻（TZ 付き ISO-8601、秒精度）。
pub fn now_iso() -> String {
    chrono::Local::now()
        .format("%Y-%m-%dT%H:%M:%S%:z")
        .to_string()
}

pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub fn validate_date(s: &str) -> AppResult<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .filter(|d| d.format("%Y-%m-%d").to_string() == s)
        .ok_or_else(|| AppError::config(format!("日付が不正です（YYYY-MM-DD）: {s}")))
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Vault 内パスの役割（ライフサイクル）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Notes,
    Inbox,
    Events,
    Journal,
    Sources,
    /// 機密・予約領域（`local/`・`.brain/`・ドット始まり等）。読取・索引とも禁止。
    Forbidden,
    /// `_brain/` やルート直下ファイル等の対象外。
    Other,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Notes => "notes",
            Role::Inbox => "inbox",
            Role::Events => "events",
            Role::Journal => "journal",
            Role::Sources => "sources",
            Role::Forbidden => "forbidden",
            Role::Other => "other",
        }
    }

    /// 外部由来で信頼できない領域か（Nonce 両側照合フレーミング対象）。
    pub fn untrusted(self) -> bool {
        matches!(self, Role::Sources | Role::Inbox)
    }

    /// 検索・閲覧の対象となる役割か。
    pub fn readable(self) -> bool {
        matches!(
            self,
            Role::Notes | Role::Inbox | Role::Events | Role::Journal | Role::Sources
        )
    }
}

fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    path == dir || path.starts_with(&format!("{dir}/"))
}

impl Vault {
    /// Vault 相対パス（`/` 区切り）の役割を判定する。
    pub fn role_of(&self, rel: &str) -> Role {
        let forbidden = crate::check::forbidden_set(&[&self.config]);
        if rel
            .split('/')
            .any(|seg| seg.starts_with('.') || seg.is_empty())
            || crate::check::is_forbidden(rel, &forbidden)
        {
            return Role::Forbidden;
        }
        let f = &self.config.folders;
        if under(rel, &f.events()) {
            Role::Events
        } else if under(rel, &f.journal) {
            Role::Journal
        } else if f.notes.all().iter().any(|n| under(rel, n)) {
            Role::Notes
        } else if under(rel, &f.inbox) {
            Role::Inbox
        } else if under(rel, &f.sources) {
            Role::Sources
        } else {
            Role::Other
        }
    }

    pub fn local_dir(&self) -> PathBuf {
        self.path(&self.config.folders.local)
    }

    /// Vault 全体の書き込みロック（`.brain/locks/<name>.lock`、OS 排他ロック）。
    pub fn lock(&self, name: &str) -> AppResult<FileLock> {
        let dir = self.state_dir().join("locks");
        fs::create_dir_all(&dir)?;
        FileLock::acquire(&dir.join(format!("{name}.lock")))
    }

    /// `lock` と同じロックを最大 `wait` だけ待って取る。取れなければ `None`。
    pub fn try_lock(&self, name: &str, wait: std::time::Duration) -> AppResult<Option<FileLock>> {
        let dir = self.state_dir().join("locks");
        fs::create_dir_all(&dir)?;
        FileLock::try_acquire_for(&dir.join(format!("{name}.lock")), wait)
    }
}

fn is_contended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock
        || e.raw_os_error().is_some()
            && e.raw_os_error() == fs2::lock_contended_error().raw_os_error()
}

/// `flock` による排他ロック（Drop で解放）。
pub struct FileLock {
    file: fs::File,
}

impl FileLock {
    /// 最大 `wait` だけ待って取得を試みる。取れなければ `Ok(None)`（競合）。
    pub fn try_acquire_for(path: &Path, wait: std::time::Duration) -> AppResult<Option<Self>> {
        use fs2::FileExt;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        let start = std::time::Instant::now();
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(Some(Self { file })),
                // 競合（別プロセスが保持）だけを再試行し、それ以外の I/O エラーは即座に返す
                Err(e) if is_contended(&e) => {
                    if start.elapsed() >= wait {
                        return Ok(None);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    return Err(AppError::runtime(format!(
                        "ロックを取得できません {}: {e}",
                        path.display()
                    )));
                }
            }
        }
    }

    pub fn acquire(path: &Path) -> AppResult<Self> {
        use fs2::FileExt;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        file.lock_exclusive().map_err(|e| {
            AppError::runtime(format!("ロックを取得できません {}: {e}", path.display()))
        })?;
        Ok(Self { file })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// 解決済みの読み書き対象。
#[derive(Debug, Clone)]
pub struct Target {
    pub abs: PathBuf,
    pub rel: String,
    pub role: Role,
}

impl Target {
    pub fn stem(&self) -> String {
        Path::new(&self.rel)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

pub fn looks_like_ulid(s: &str) -> bool {
    s.len() == 26 && s.parse::<ulid::Ulid>().is_ok() && s.chars().all(|c| c.is_ascii_alphanumeric())
}

/// frontmatter の `id` を読む（先頭 4KB のみ）。
fn head_id(path: &Path) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    for line in lines {
        if line.trim_end() == "---" {
            break;
        }
        if let Some(v) = line.strip_prefix("id:") {
            return Some(v.trim().trim_matches(['"', '\'']).to_string());
        }
    }
    None
}

impl Vault {
    /// `<id|path|title>` を解決する。Vault 外・禁止領域・シンボリックリンク経由の脱出は拒否する。
    pub fn resolve_target(&self, spec: &str) -> AppResult<Target> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err(AppError::config("対象が空です"));
        }
        if looks_like_ulid(spec) {
            let walker = walkdir::WalkDir::new(&self.root)
                .into_iter()
                .filter_entry(|e| {
                    e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.')
                });
            for e in walker.flatten() {
                if !e.file_type().is_file() || e.path().extension().is_none_or(|x| x != "md") {
                    continue;
                }
                let rel = self.rel(e.path());
                if !self.role_of(&rel).readable() {
                    continue;
                }
                // frontmatter の id、または `<ulid>.md`（L0 の inbox 等）
                if e.path().file_stem().is_some_and(|s| s == spec)
                    || head_id(e.path()).as_deref() == Some(spec)
                {
                    return self.check_target(e.path());
                }
            }
            return Err(AppError::config(format!("ID が見つかりません: {spec}")));
        }
        let rel_spec = spec.replace('\\', "/");
        let mut candidates: Vec<String> = vec![rel_spec.clone()];
        if !rel_spec.ends_with(".md") {
            candidates.push(format!("{rel_spec}.md"));
        }
        for c in &candidates {
            let p = Path::new(c);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                // 字句的に禁止領域を指す指定は存在確認前に拒否する
                if self.role_of(c.trim_start_matches("./")) == Role::Forbidden {
                    return Err(AppError::config(format!("読み書き禁止領域です: {c}")));
                }
                self.root.join(p)
            };
            if abs.is_file() {
                return self.check_target(&abs);
            }
        }
        if rel_spec.ends_with(".md") || Path::new(&rel_spec).is_absolute() {
            return Err(AppError::config(format!("対象が見つかりません: {spec}")));
        }
        // タイトル解決：notes 全要素の配下（直下・サブフォルダとも）を同一の正規化（NFC＋小文字化）で
        // 照合する。直下を優先しない（別階層の同名を隠して誤ったノートに確定させない）。
        let suffix = crate::check::fold(&format!("/{rel_spec}.md"));
        let hits: Vec<PathBuf> = self
            .notes_md_files()
            .into_iter()
            .filter(|p| crate::check::fold(&format!("/{}", self.rel(p))).ends_with(&suffix))
            .collect();
        match hits.as_slice() {
            [] => Err(AppError::config(format!("対象が見つかりません: {spec}"))),
            [one] => self.check_target(one),
            many => Err(AppError::config(format!(
                "タイトル {spec:?} に一致するノートが複数あります（パスで指定してください）: {}",
                many.iter()
                    .map(|p| self.rel(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    fn check_target(&self, abs: &Path) -> AppResult<Target> {
        let canon = abs.canonicalize()?;
        let rel = canon
            .strip_prefix(&self.root)
            .map_err(|_| AppError::config(format!("Vault 外のパスです: {}", abs.display())))?
            .to_string_lossy()
            .replace('\\', "/");
        let role = self.role_of(&rel);
        if !role.readable() {
            return Err(AppError::config(format!("読み書き禁止領域です: {rel}")));
        }
        if canon.extension().is_none_or(|x| x != "md") {
            return Err(AppError::config(format!("Markdown ではありません: {rel}")));
        }
        Ok(Target {
            abs: canon,
            rel,
            role,
        })
    }
}

/// 現物照合済みの読み取り結果（サイズ・rev・mtime は開いたファイルから取得）。
#[derive(Debug, Clone)]
pub struct Verified {
    pub rel: String,
    pub role: Role,
    pub data: Vec<u8>,
    pub rev: String,
    pub mtime_ns: i64,
    pub size: u64,
}

/// 最終要素のシンボリックリンクを辿らずに開く。
fn open_nofollow(path: &Path) -> std::io::Result<fs::File> {
    let mut o = OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)
}

impl Vault {
    /// Vault 相対の論理パスを、実体の役割を確かめて読む（索引・検索・閲覧・更新で共通）。
    ///
    /// 役割は論理パスで判定し、経路上のディレクトリとファイル自体のシンボリックリンクは辿らない
    /// （正規化後の親ディレクトリが論理パスと一致することを読取の前後で確認する）。
    pub fn read_verified(&self, rel: &str) -> AppResult<Verified> {
        let role = self.role_of(rel);
        if !role.readable() {
            return Err(AppError::config(format!("読み書き禁止領域です: {rel}")));
        }
        if !rel.ends_with(".md") {
            return Err(AppError::config(format!("Markdown ではありません: {rel}")));
        }
        let abs = self.root.join(rel);
        let parent = abs
            .parent()
            .ok_or_else(|| AppError::config(format!("不正なパスです: {rel}")))?
            .to_path_buf();
        let same_route = || parent.canonicalize().is_ok_and(|c| c == parent);
        if !same_route() {
            return Err(AppError::config(format!(
                "シンボリックリンク経由のパスは扱いません: {rel}"
            )));
        }
        let mut f = open_nofollow(&abs).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::config(format!("対象が見つかりません: {rel}"))
            } else {
                AppError::config(format!("{rel} を開けません（シンボリックリンク等）: {e}"))
            }
        })?;
        let meta = f.metadata()?;
        if !meta.is_file() {
            return Err(AppError::config(format!(
                "通常ファイルではありません: {rel}"
            )));
        }
        let mut data = Vec::with_capacity(meta.len() as usize);
        f.read_to_end(&mut data)?;
        if !same_route() {
            return Err(AppError::config(format!(
                "読取中に経路が差し替えられました: {rel}"
            )));
        }
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i64);
        Ok(Verified {
            rel: rel.to_string(),
            role,
            rev: sha256_hex(&data),
            size: data.len() as u64,
            data,
            mtime_ns,
        })
    }
}

/// 同一ディレクトリの一時ファイル → fsync → rename による原子的置換。
pub fn atomic_replace(path: &Path, content: &[u8]) -> AppResult<()> {
    let dir = path
        .parent()
        .ok_or_else(|| AppError::runtime("親ディレクトリがありません"))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.tmp-{}", ulid::Ulid::new()));
    let result = (|| -> AppResult<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lock_contention_is_retried() {
        use std::io::{Error, ErrorKind};
        assert!(is_contended(&Error::from(ErrorKind::WouldBlock)));
        assert!(is_contended(&fs2::lock_contended_error()));
        assert!(!is_contended(&Error::from(ErrorKind::PermissionDenied)));
    }

    #[test]
    fn actor_validation() {
        assert_eq!(resolve_actor(Some("human")).unwrap(), "human");
        assert!(resolve_actor(Some("agent:claude")).is_ok());
        assert!(resolve_actor(Some("bot:mobile-1")).is_ok());
        assert_eq!(resolve_actor(Some("unknown")).unwrap(), "unknown");
        assert!(resolve_actor(Some("agent:")).is_err());
        assert!(resolve_actor(Some("someone")).is_err());
        assert!(resolve_actor(Some("agent:a b")).is_err());
    }

    #[test]
    fn date_validation() {
        assert!(validate_date("2026-12-21").is_ok());
        assert!(validate_date("2026-2-1").is_err());
        assert!(validate_date("2026-02-30").is_err());
    }
}
