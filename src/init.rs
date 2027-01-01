//! `brain init`：Vault の骨格を生成する（既存ファイルは上書きしない）。

use crate::config::{
    CONFIG_PATH, Config, DEFAULT_INBOX, DEFAULT_JOURNAL, DEFAULT_LOCAL, DEFAULT_NOTES,
    DEFAULT_SOURCES,
};
use crate::error::{AppError, AppResult};
use crate::output::Output;
use crate::vault::{Vault, publish_new};
use serde_json::json;
use std::fs;
use std::path::Path;

pub const DAILY_EVENTS_BASE: &str = r#"filters:
  and:
    - type == "event"
    - 'if(this.date, date == date(this.date), date == date(this.file.basename))'
views:
  - type: table
    name: 当日イベント
    order:
      - created
      - by
      - summary
      - file.name
    sort:
      - property: created
        direction: ASC
"#;

/// 案件一覧（`type: project`）。brief と同じく `status` 省略は進行中とみなさない点に注意（明示推奨）。
pub const PROJECTS_BASE: &str = r#"filters:
  and:
    - type == "project"
views:
  - type: table
    name: 進行中の案件
    filters:
      and:
        - status == "active"
    order:
      - file.name
      - status
      - tags
      - created
      - file.folder
    sort:
      - property: file.name
        direction: ASC
  - type: table
    name: 全案件
    order:
      - file.name
      - status
      - tags
      - created
      - file.folder
    sort:
      - property: status
        direction: ASC
      - property: file.name
        direction: ASC
"#;

/// 人間日誌テンプレート。日付型の `date` プロパティを持たせ、`daily-events.base` はそれで当日を
/// 判定する（`[journal] daily_path` のファイル名が日付でなくても動く。無い日誌はファイル名で照合）。
pub const DAILY_TEMPLATE: &str =
    "---\ndate: {{date}}\n---\n# {{date}}\n\n\n\n![[_brain/views/daily-events.base]]\n";

pub const GITIGNORE: &str = "90-local/\n.brain/\n.obsidian/workspace*.json\n.claude/skills/\n";

pub const AGENTS_MD: &str = r#"# AGENTS.md（agent-brain Vault）

この Vault は `brain` CLI で管理する Obsidian 外部脳です。検索・閲覧・書き込みは原則 `brain` 経由で行います。

## 起動時・検索（トークン節約のため `ls`/`cat` 全件列挙を避ける）
- 起動時: `brain brief` で進行中の案件・未処理の inbox・直近のイベントを把握する。
- 検索: `brain find "<語>"`（複数語指定可。`superseded` は最新決定へ自動リダイレクト、`retracted`/`90-local/` は自動除外）。
- 詳細閲覧: `brain read "<target>"`（`--json` で CAS 更新用の `rev` を取得）。

## 書き込みルール（書込後は索引が自動更新され、すぐ `brain find` で見つかる）
- 思いつき・未整理の入力: `brain capture "<text>" --by agent:<name>`（00-inbox/ に新規作成）
- 出来事: `brain journal add "<text>" --by agent:<name>`（10-journal/events/ に新規作成）。後で必要になり、Git・PR・ノートのどこにも残らないことだけを書く。
- 新しい知識・案件・決定: `brain note new "<title>" --type note|project|decision --body "<text>" --by agent:<name>`（`--body -` で stdin、`--dir` でサブフォルダ）
- 既存ノートの変更（いずれも `brain read --json` の `rev` を `--expected-rev` に渡す）:
  - 本文の書き換え: `brain note update "<target>" --expected-rev <rev> "<text>"`
  - 1 か所だけの置換（frontmatter も可）: `brain note edit "<target>" --expected-rev <rev> --old "<前>" --new "<後>"`
  - 誤記訂正: `brain correct "<target>" --expected-rev <rev> "<text>"`
  - 決定の世代交代（新ノート作成＋旧版凍結）: `brain supersede "<target>" --expected-rev <rev> --title "<新題>" --by agent:<name> "<text>"`
  - 撤回: `brain retract "<target>" --expected-rev <rev> --reason "<理由>"`（誤った世代交代は `--restore-previous` で直前版を戻す）
  - 改名: `brain mv "<target>" "<新題>" --expected-rev <rev>`
- `--by` を省略すると来歴は `unknown`（環境変数 `AGENT_BRAIN_BY` で既定値を設定可）。
- 人間日誌 `10-journal/YYYY-MM/YYYY-MM-DD.md` には絶対に書かない。
- `00-inbox/`・`10-journal/events/` の既存ファイルを編集しない（Create-only）。
- `20-sources/` の原本本文を改変しない（Write-once）。
- `90-local/` の内容を読み出して外部へ出さない・コミットしない。

## 反復する教訓と整理
- ユーザーに訂正されたとき・自分の失敗に気づいたときは、その場で `brain note new "<状況と教訓>" --tags mistake,<主題> --by agent:<name> --body "<何が起きたか／次にどう判断するか>"` で 1 件記録する。
  - 対象は今後の別の作業にも当てはまるもの（「いつも」「前にも」と言われた好みを含む）。その場限りの仕様変更や微調整は記録しない。
  - 主題は 1 つだけ。`brain reflect --prepare` の反復シグナル一覧にあればそれを使う（同じ主題が 2 件以上で昇格候補になる）。
  - 再発は既存ノートに追記せず、題を変えて新しく作る（追記は件数に入らない）。
- 整理: `brain reflect --prepare` の内容と ops の例を見て ops JSON を作り、`brain reflect --apply --file ops.json --by agent:<name>` で適用する。
- ルールの卒業など承認待ちは保存されるので、人間の承認後に `brain reflect --approve-pending` で適用する。

## 検査・コミット
- コミット時は自分が変更したファイルのみを `git add` する（`git add -A` で他人の未コミット変更を巻き込まない）。
- コミット前に `brain check --staged` が自動実行される。違反で止まったら回避せず原因を直す（他人の未コミット変更が原因ならステージから外す）。
- Vault の全変更をまとめて commit・push するなら `brain sync`（ステージ済みの変更があると止まる）。
"#;

pub const CLAUDE_MD: &str = "@AGENTS.md\n";

pub const BRAIN_REFLECT_SKILL: &str = r#"---
name: brain-reflect
description: brain brief に未処理 inbox や反復シグナルが出たときに、brain reflect --prepare で候補を確認し、ops JSON を生成して brain reflect --apply で安全に整理・スキル昇格・機械チェック卒業を行う手順。
metadata:
  managed-by: agent-brain
---
# brain-reflect

## いつ使うか
- `brain brief` の「メンテナンス待ち」に未処理の `00-inbox/` や反復シグナルが表示されたとき。
- ユーザーから「Vault を整理して」「教訓をスキル化／チェックに卒業させて」と頼まれたとき。

## 手順
1. `brain reflect --prepare` を実行し、未処理 `00-inbox/`・反復シグナル・現行スキル/チェック・`ops` JSON 例を確認する。
2. 抜粋だけでは判断できないノートや長文の `00-inbox/` は `brain read "<path>"` で原文を確認する。
3. 以下の基準で `ops` JSON（`{"ops":[...]}`）を作成する。
   - 未処理 `00-inbox/`: `promote_inbox`（日常整理。`--approve` 不要）
   - 根拠 2 件以上の反復手順: `promote_skill`（上限超過時は `retire_skill` を同時指定）
   - 根拠 2 件以上の機械判定ルール: `graduate_check`（元の散文ルールノートがあれば `supersede_note` を併記）
4. `brain reflect --apply --file - --by agent:<name>` に JSON を渡して適用する（`graduate_check` は自動で承認保留に保存される）。
5. 承認保留（`pending_approval`）が出たら、変更内容と対象チェックをユーザーに 3 行以内で提示し、承諾を得てから `brain reflect --approve-pending` を実行する。

## 既存ノート整理の判断基準（週次・棚卸し時）
日常の `ops` JSON 適用とは別に、棚卸し時は `brain lint` / `brain find` を手掛かりに次の 5 観点で少しずつ整える。既存ノートの変更は必ず `brain read --json` で取得した `rev` を `--expected-rev` に渡す。

- **ノート分割（`oversize`）**: 粒度を機械的に揃えず、複数の結論・別トピック・時系列ログが混ざっているものだけ 1 トピック 1 ファイルに分ける（1 トピックの表や一覧は無理に割らない）。書き直しや要約時は AI の過去要約だけでなく元の一次情報（`20-sources/`・`10-journal/`）に当たり直し、ニュアンスや例外の劣化を防ぐ。
- **重複統合**: 同じ主張や手順が別名の 2 ノートに割れていたら 1 つへ寄せ、旧側は `brain supersede`（後継へ案内）または `brain retract`（検索から除外）で整理する。統合時は「結論」だけでなく **なぜそう決めたか・何を却下したか** を必ず残す。
- **退役・鮮度管理**: 「古い・未参照」という理由だけで `retract` しない（復旧手順や安全制約など、低頻度だが重要な知識を守る）。完了案件は `status: done`、矛盾や陳腐化が明確なノートだけ `brain retract --reason "<理由>"` で視界から外す。揮発しやすい一時情報だけを短期で整理する。
- **Skill 昇格・退役**: 同じ手順や同じ失敗（`tags: mistake`）が 2 件以上揃ったら `promote_skill` を検討する。失敗ノートや手順は「禁止事項」だけを書くと AI が過剰に慎重になるため、「何が起き、次にどう判断するか」を残す。増えすぎ・形骸化を防ぐため上限管理と `retire_skill`（One-In-One-Out）を保つ。
- **信念抽出（`30-notes/self/beliefs/` 等）**: 別の文脈で同じ判断軸が 2 回以上現れたときだけ抽出する。新規作成は慎重に、まずは既存ノートへの実例追記を優先する。迷うものは独断で確定せず、報告でオーナーに確認する。
"#;

/// Git から除外すべき隔離領域（設定先＋予約済みの旧・新ローカル領域。設定先が先頭、重複なし）。
fn isolation_dirs(local: &str) -> Vec<String> {
    let mut out = vec![local.trim_end_matches('/').to_string()];
    for r in crate::check::RESERVED_FORBIDDEN {
        if let Some(d) = r.strip_suffix('/')
            && !d.starts_with('.')
            && !out
                .iter()
                .any(|o| crate::check::fold(o) == crate::check::fold(d))
        {
            out.push(d.to_string());
        }
    }
    out
}

/// `.gitignore` の既定内容（隔離領域をすべて除外し、続けて既定の残りの行）。
fn gitignore_for(local: &str) -> String {
    let rest = GITIGNORE
        .strip_prefix(&format!("{DEFAULT_LOCAL}/\n"))
        .unwrap_or(GITIGNORE);
    let mut out: String = isolation_dirs(local)
        .iter()
        .map(|d| format!("{d}/\n"))
        .collect();
    out.push_str(rest);
    out
}

/// 同梱テンプレート中の既定フォルダ名（`00-inbox/` 等）を解決済みの `[folders]` に一括置換する。
pub fn render_template(text: &str, cfg: &Config) -> String {
    let f = &cfg.folders;
    let map: [(&str, &str); 5] = [
        (DEFAULT_INBOX, f.inbox.as_str()),
        (DEFAULT_JOURNAL, f.journal.as_str()),
        (DEFAULT_SOURCES, f.sources.as_str()),
        (DEFAULT_NOTES, f.notes.primary()),
        (DEFAULT_LOCAL, f.local.as_str()),
    ];
    let re = regex::Regex::new(&format!(
        "(^|[^-A-Za-z0-9_])({})/",
        map.iter()
            .map(|(d, _)| regex::escape(d))
            .collect::<Vec<_>>()
            .join("|")
    ))
    .expect("valid regex");
    re.replace_all(text, |c: &regex::Captures| {
        let to = map
            .iter()
            .find(|(d, _)| *d == &c[2])
            .map_or(&c[2], |(_, t)| t.trim_end_matches('/'));
        format!("{}{to}/", &c[1])
    })
    .into_owned()
}

/// `.gitignore` の本文だけから `dir/` 配下が除外されるかを近似判定する（Git 外の Vault 用）。
///
/// 最後に一致した行が勝つ（`!` 否定で再包含されたら未除外）。`dir`・`/dir`・`dir/`・`dir/**` 等を一致とみなす。
fn gitignore_covers(text: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    let mut ignored = false;
    for l in text.lines().map(str::trim) {
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let (neg, pat) = match l.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, l),
        };
        let pat = pat
            .trim_start_matches('/')
            .trim_end_matches("/**")
            .trim_end_matches("/*")
            .trim_end_matches('/');
        if pat == dir {
            ignored = !neg;
        }
    }
    ignored
}

/// `dir/` 配下が実際に Git から除外されるか。Git 管理下なら `git check-ignore` の実効判定
/// （否定パターン・下位の .gitignore・exclude 設定を含む）、それ以外は `.gitignore` の近似判定。
fn effectively_ignored(root: &Path, dir: &str) -> bool {
    let probe = format!("{}/.agent-brain-ignore-probe", dir.trim_end_matches('/'));
    if crate::git::toplevel(root).is_some()
        && let Ok(st) = crate::git::git(root)
            .args(["check-ignore", "-q", "--no-index", "--", &probe])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        && matches!(st.code(), Some(0 | 1))
    {
        return st.code() == Some(0);
    }
    let text = fs::read_to_string(root.join(".gitignore")).unwrap_or_default();
    gitignore_covers(&text, dir)
}

pub fn engine_lock() -> String {
    format!("version = \"{}\"\n", env!("CARGO_PKG_VERSION"))
}

pub fn run(path: &Path) -> AppResult<Output> {
    fs::create_dir_all(path)
        .map_err(|e| AppError::runtime(format!("{} を作成できません: {e}", path.display())))?;
    let root = path.canonicalize()?;
    let mut created = Vec::new();
    let mut skipped = Vec::new();
    let mut warnings = Vec::new();

    // 既存の設定があれば、その [folders] に合わせて骨格を作る（移動ゼロ移行）
    let existing = root.join(CONFIG_PATH).exists();
    let cfg = if existing {
        Vault::open(&root)?.config
    } else {
        Config::default()
    };
    let f = &cfg.folders;
    let local = f.local.trim_end_matches('/').to_string();
    let mut keep_dirs: Vec<String> = vec![f.inbox.clone(), f.events()];
    keep_dirs.extend(f.notes.all().iter().cloned());
    keep_dirs.push(format!("{}/_files", f.sources));
    let local_dirs: Vec<String> = ["private", "blob", "trash"]
        .iter()
        .map(|d| format!("{local}/{d}"))
        .collect();

    let mut new_dirs = Vec::new();
    for dir in keep_dirs.iter().chain(local_dirs.iter()) {
        let d = root.join(dir);
        crate::vault::ensure_no_symlink(&root, &d)?;
        if !d.exists() {
            fs::create_dir_all(&d)?;
            created.push(format!("{dir}/"));
            new_dirs.push(dir.clone());
        }
    }

    let config = Config::default().to_toml();
    let lock = engine_lock();
    let gitignore = gitignore_for(&local);
    let agents_md = render_template(AGENTS_MD, &cfg);
    let reflect_skill = render_template(BRAIN_REFLECT_SKILL, &cfg);
    let mut files: Vec<(String, &str)> = vec![
        (CONFIG_PATH.into(), config.as_str()),
        ("_brain/views/daily-events.base".into(), DAILY_EVENTS_BASE),
        ("_brain/views/projects.base".into(), PROJECTS_BASE),
        ("_brain/templates/daily.md".into(), DAILY_TEMPLATE),
        (".gitignore".into(), gitignore.as_str()),
        ("AGENTS.md".into(), agents_md.as_str()),
        ("CLAUDE.md".into(), CLAUDE_MD),
        (
            ".agents/skills/brain-reflect/SKILL.md".into(),
            reflect_skill.as_str(),
        ),
        (".brain/engine.lock".into(), lock.as_str()),
    ];
    // 既存ユーザーフォルダには触れず、今回作ったフォルダにだけ .gitkeep を置く
    for dir in keep_dirs.iter().filter(|d| new_dirs.contains(d)) {
        files.push((format!("{dir}/.gitkeep"), ""));
    }
    for (rel, content) in files {
        let p = root.join(&rel);
        crate::vault::ensure_no_symlink(&root, &p)?;
        if p.exists() {
            skipped.push(rel);
            continue;
        }
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        publish_new(&p, content.as_bytes())?;
        created.push(rel);
    }

    if skipped.iter().any(|s| s == ".gitignore") {
        // 設定先は常に、予約済みの旧・新ローカル領域は実在する場合（移行時の同居）に検査する
        for (i, dir) in isolation_dirs(&local).iter().enumerate() {
            if i > 0 && !root.join(dir).is_dir() {
                continue;
            }
            if !effectively_ignored(&root, dir) {
                warnings.push(format!(
                    ".gitignore で {dir}/ が除外されていません（ローカル隔離領域がコミット対象になります。`{dir}/` を追記し、否定パターンで再包含していないか確認してください）"
                ));
            }
        }
    }

    let mut human = format!("Vault を初期化しました: {}\n", root.display());
    if existing {
        human.push_str(&format!(
            "  既存の {CONFIG_PATH} の [folders] に合わせました（notes: {}）\n",
            f.notes.display()
        ));
    }
    for c in &created {
        human.push_str(&format!("  + {c}\n"));
    }
    for s in &skipped {
        human.push_str(&format!("  = {s}（既存のため保持）\n"));
    }
    for w in &warnings {
        human.push_str(&format!("  ! {w}\n"));
    }
    human.push_str("次の手順: git init → brain hooks install → brain connect all → brain doctor\n");
    Ok(Output::new(
        "init",
        json!({
            "vault": root.to_string_lossy(),
            "created": created,
            "skipped": skipped,
            "hints": warnings,
        }),
        human,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_md_within_budget() {
        assert!(AGENTS_MD.len() <= crate::config::DEFAULT_AGENTS_MD_MAX_BYTES as usize);
    }

    #[test]
    fn templates_follow_resolved_folders() {
        let def = Config::default();
        assert_eq!(render_template(AGENTS_MD, &def), AGENTS_MD);
        let legacy = Config::parse(
            "[folders]\ninbox = \"inbox\"\njournal = \"journal\"\nnotes = \"notes\"\nsources = \"sources\"\nlocal = \"local\"",
        )
        .unwrap();
        let md = render_template(AGENTS_MD, &legacy);
        assert!(
            md.contains("`inbox/`") && md.contains("`local/`") && md.contains("journal/events/")
        );
        assert!(!md.contains("00-inbox") && !md.contains("90-local") && !md.contains("10-journal"));
        assert!(AGENTS_MD.contains("`00-inbox/`") && AGENTS_MD.contains("`20-sources/`"));
    }

    #[test]
    fn gitignore_follows_resolved_local() {
        // 設定先と予約済みの旧・新ローカル領域をすべて含む
        assert!(gitignore_for("90-local").starts_with("90-local/\nlocal/\n.brain/\n"));
        assert!(gitignore_for("local").starts_with("local/\n90-local/\n.brain/\n"));
        assert!(gitignore_for("x/priv").starts_with("x/priv/\nlocal/\n90-local/\n"));
        assert!(gitignore_covers("x\n/90-local/\n", "90-local"));
        assert!(gitignore_covers("90-local\n", "90-local"));
        assert!(gitignore_covers("90-local/**\n", "90-local"));
        assert!(!gitignore_covers("local/\n", "90-local"));
        // 後続の否定パターンで再包含されたら未除外
        assert!(!gitignore_covers("90-local/\n!90-local/\n", "90-local"));
        assert!(gitignore_covers("!90-local/\n90-local/\n", "90-local"));
    }
}
