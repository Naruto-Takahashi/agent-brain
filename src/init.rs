//! `brain init`：Vault の骨格を生成する（既存ファイルは上書きしない）。

use crate::config::Config;
use crate::error::{AppError, AppResult};
use crate::output::Output;
use crate::vault::publish_new;
use serde_json::json;
use std::fs;
use std::path::Path;

pub const DAILY_EVENTS_BASE: &str = r#"filters:
  and:
    - type == "event"
    - date == date(this.file.basename)
views:
  - type: table
    name: 当日イベント
    order:
      - created
      - by
      - file.name
    sort:
      - property: created
        direction: ASC
"#;

pub const DAILY_TEMPLATE: &str = "# {{date}}\n\n\n\n![[_brain/views/daily-events.base]]\n";

pub const GITIGNORE: &str = "local/\n.brain/\n.obsidian/workspace*.json\n.claude/skills/\n";

pub const AGENTS_MD: &str = r#"# AGENTS.md（agent-brain Vault）

この Vault は `brain` CLI で管理する Obsidian 外部脳です。検索・閲覧・書き込みは原則 `brain` 経由で行います。

## 起動時・検索（トークン節約のため `ls`/`cat` 全件列挙を避ける）
- 起動時: `brain brief` で進行中の案件・未処理の inbox・直近のイベントを把握する。
- 検索: `brain find "<語>"`（複数語指定可。`superseded` は最新決定へ自動リダイレクト、`retracted`/`local/` は自動除外）。
- 詳細閲覧: `brain read "<target>"`（`--json` で CAS 更新用の `rev` を取得）。

## 書き込みルール（書込後は索引が自動更新され、すぐ `brain find` で見つかる）
- 思いつき・未整理の入力: `brain capture "<text>" --by agent:<name>`（inbox/ に新規作成）
- 作業ログ・出来事: `brain journal add "<text>" --by agent:<name>`（journal/events/ に新規作成）
- 新しい知識・案件・決定: `brain note new "<title>" --type note|project|decision --body "<text>" --by agent:<name>`（`--body -` で stdin）
- 既存ノートの変更（いずれも `brain read --json` の `rev` を `--expected-rev` に渡す）:
  - 本文の書き換え: `brain note update "<target>" --expected-rev <rev> "<text>"`
  - 誤記訂正: `brain correct "<target>" --expected-rev <rev> "<text>"`
  - 決定の世代交代（新ノート作成＋旧版凍結）: `brain supersede "<target>" --expected-rev <rev> --title "<新題>" --by agent:<name> "<text>"`
  - 撤回: `brain retract "<target>" --expected-rev <rev> --reason "<理由>"`（誤った世代交代は `--restore-previous` で直前版を戻す）
  - 改名: `brain mv "<target>" "<新題>" --expected-rev <rev>`
- `--by` を省略すると来歴は `unknown`（環境変数 `AGENT_BRAIN_BY` で既定値を設定可）。
- 人間日誌 `journal/YYYY-MM/YYYY-MM-DD.md` には絶対に書かない。
- `inbox/`・`journal/events/` の既存ファイルを編集しない（Create-only）。
- `sources/` の原本本文を改変しない（Write-once）。
- `local/` の内容を読み出して外部へ出さない・コミットしない。

## 反復する教訓と整理
- 同じ失敗・教訓は `brain note new "<題>" --tags mistake,<主題> --by agent:<name> --body "..."` で記録する（同じ主題が 2 件以上で反復シグナルになる）。
- 整理: `brain reflect --prepare` の内容と ops の例を見て ops JSON を作り、`brain reflect --apply --file ops.json --by agent:<name>` で適用する。
- ルールの卒業など承認待ちは保存されるので、人間の承認後に `brain reflect --approve-pending` で適用する。

## 検査・コミット
- コミット時は自分が変更したファイルのみを `git add` する（`git add -A` で他人の未コミット変更を巻き込まない）。
- コミット前に `brain check --staged` が自動実行される。違反で止まったら回避せず原因を直す（他人の未コミット変更が原因ならステージから外す）。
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
- `brain brief` の「メンテナンス待ち」に未処理の `inbox/` や反復シグナルが表示されたとき。
- ユーザーから「Vault を整理して」「教訓をスキル化／チェックに卒業させて」と頼まれたとき。

## 手順
1. `brain reflect --prepare` を実行し、未処理 `inbox/`・反復シグナル・現行スキル/チェック・`ops` JSON 例を確認する。
2. 抜粋だけでは判断できないノートや長文の `inbox/` は `brain read "<path>"` で原文を確認する。
3. 以下の基準で `ops` JSON（`{"ops":[...]}`）を作成する。
   - 未処理 `inbox/`: `promote_inbox`（日常整理。`--approve` 不要）
   - 根拠 2 件以上の反復手順: `promote_skill`（上限超過時は `retire_skill` を同時指定）
   - 根拠 2 件以上の機械判定ルール: `graduate_check`（元の散文ルールノートがあれば `supersede_note` を併記）
4. `brain reflect --apply --file - --by agent:<name>` に JSON を渡して適用する（`graduate_check` は自動で承認保留に保存される）。
5. 承認保留（`pending_approval`）が出たら、変更内容と対象チェックをユーザーに 3 行以内で提示し、承諾を得てから `brain reflect --approve-pending` を実行する。
"#;

pub const FOLDERS_GITKEEP: [&str; 4] = ["inbox", "journal/events", "notes", "sources/_files"];
pub const FOLDERS_LOCAL: [&str; 3] = ["local/private", "local/blob", "local/trash"];

pub fn engine_lock() -> String {
    format!("version = \"{}\"\n", env!("CARGO_PKG_VERSION"))
}

pub fn run(path: &Path) -> AppResult<Output> {
    fs::create_dir_all(path)
        .map_err(|e| AppError::runtime(format!("{} を作成できません: {e}", path.display())))?;
    let root = path.canonicalize()?;
    let mut created = Vec::new();
    let mut skipped = Vec::new();

    for dir in FOLDERS_GITKEEP.iter().chain(FOLDERS_LOCAL.iter()) {
        let d = root.join(dir);
        if !d.exists() {
            fs::create_dir_all(&d)?;
            created.push(format!("{dir}/"));
        }
    }

    let config = Config::default().to_toml();
    let lock = engine_lock();
    let mut files: Vec<(String, &str)> = vec![
        ("_brain/config.toml".into(), config.as_str()),
        ("_brain/views/daily-events.base".into(), DAILY_EVENTS_BASE),
        ("_brain/templates/daily.md".into(), DAILY_TEMPLATE),
        (".gitignore".into(), GITIGNORE),
        ("AGENTS.md".into(), AGENTS_MD),
        ("CLAUDE.md".into(), CLAUDE_MD),
        (
            ".agents/skills/brain-reflect/SKILL.md".into(),
            BRAIN_REFLECT_SKILL,
        ),
        (".brain/engine.lock".into(), lock.as_str()),
    ];
    for dir in FOLDERS_GITKEEP {
        files.push((format!("{dir}/.gitkeep"), ""));
    }
    for (rel, content) in files {
        let p = root.join(&rel);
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

    let mut human = format!("Vault を初期化しました: {}\n", root.display());
    for c in &created {
        human.push_str(&format!("  + {c}\n"));
    }
    for s in &skipped {
        human.push_str(&format!("  = {s}（既存のため保持）\n"));
    }
    human.push_str("次の手順: git init → brain hooks install → brain connect all → brain doctor\n");
    Ok(Output::new(
        "init",
        json!({"vault": root.to_string_lossy(), "created": created, "skipped": skipped}),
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
}
