<div align="center">

**日本語** | [English](./README.en.md)

# agent-brain (`brain`)

**導入 1 コマンドで、全自動で腐らず育つ Obsidian 外部脳。**

[![Platform](https://img.shields.io/badge/macOS%20%7C%20Linux%20%7C%20WSL2-111827?style=for-the-badge)](https://github.com/Naruto-Takahashi/agent-brain/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-2563EB?style=for-the-badge)](./LICENSE)

[![Rust](https://img.shields.io/badge/Rust-000000?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![SQLite FTS5](https://img.shields.io/badge/SQLite%20FTS5-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://www.sqlite.org/fts5.html)
[![Obsidian](https://img.shields.io/badge/Obsidian-7C3AED?style=flat-square&logo=obsidian&logoColor=white)](https://obsidian.md/)
[![Agent Skills](https://img.shields.io/badge/Agent%20Skills-059669?style=flat-square)](https://agentskills.io/)
[![CI](https://img.shields.io/github/actions/workflow/status/Naruto-Takahashi/agent-brain/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Naruto-Takahashi/agent-brain/actions/workflows/ci.yml)

[体験イメージ](#01--こうやって動く会話の裏で回る体験) · [5分クイックスタート](#02--5分クイックスタート) · [他ツールとの棲み分け](#03--他ツールとの棲み分け併用) · [自律ループ](#04--全自動で腐らず育つ仕組み) · [実測ベンチマーク](#05--実測ベンチマーク) · [コマンド一覧](#07--コマンド一覧)

</div>

`agent-brain` は、Claude Code・Codex・Antigravity などの複数 AI エージェントと Obsidian Vault を共有し、**使い続けるほど自動で整理・蒸留され、腐らず育っていく外部脳**を最小の導入コストで提供する、Rust 単一バイナリ CLI（`brain`）です。

| これまでの外部脳の悩み | `agent-brain` の解決 |
| :--- | :--- |
| 導入やメンテナンスが面倒で、すぐ放置されて「墓場」になる | 1 コマンドで導入でき、日常の `inbox` 整理から反復パターンのスキル化・機械チェックへの卒業（元ルールの退役）まで自律的に回る |
| ノートやルールが増えるほど起動文脈が肥大化し、トークンを食う | 起動文脈は固定出力予算（`brief` 約 500〜650 B）、索引経由の軽量取得、日本語 2-gram FTS5 で 12 ms 検索、旧決定は最新へ自動リダイレクト |
| 自動化を任せたくても、大事なメモや設定を壊されるのが怖い | `brain` CLI の書き先を人間日誌・一次資料から分離し、変更は Git 履歴（コミット済み分）とローカル退避（`90-local/trash/`）から戻せる。最終防衛線は CI の `brain check --range` なので、日常の整理を安心して任せられる |

---

## 01 ｜ こうやって動く（会話の裏で回る体験）

人間が毎回 CLI コマンドを打つ必要はありません。普段どおり Claude Code・Codex・Antigravity と話すだけで、裏で `brain` が記憶と代謝を回します。

```text
Day 1（Claude Code）
  あなた: 「認証方式は JWT から HttpOnly Cookie の Session 認証に変えよう」
  Claude: brain supersede で旧「認証方式JWT」を凍結し、「認証方式Session」を作成

Day 2（Codex）
  あなた: 「この前の JWT の認証方針に沿って API 設計して」
  Codex:  brain find "JWT" → 旧ノートではなく最新の「認証方式Session」へ自動案内
          「認証方式は昨日 Session に更新されています。そちらを前提に設計しますね」

Day 5（同じ失敗が 2 回起きた）
  brief:  「反復シグナル 1 組（tag:decision-todo ×2）→ brain reflect --prepare」
  AI:     同梱スキル brain-reflect で機械チェック（_brain/checks/no-todo-in-decisions.toml）
          への卒業を提案 → 承認後、元の散文ルールを superseded 退役 → 3 回目は pre-commit が阻止
```

---

## 02 ｜ 5分クイックスタート

### A. AI エージェントに任せて導入（最短・おすすめ）

お使いの Claude Code / Codex / Antigravity に、そのまま貼ってください。

**新しく Vault を作る場合：**

```text
https://github.com/Naruto-Takahashi/agent-brain の README に従って brain をインストールし、現在のディレクトリを新しい外部脳 Vault として初期化（brain init / git init / brain hooks install / brain connect all / brain doctor）して。
```

**すでに運用中の Obsidian Vault から移行する場合（既存ファイルは一切上書きされません）：**

```text
https://github.com/Naruto-Takahashi/agent-brain の README に従って brain をインストールし、この既存 Obsidian Vault に非破壊で導入して。既存の AGENTS.md やノートは上書きせず、必要なら _brain/config.toml の [folders] を現在のフォルダ構成に合わせて設定し、brain hooks install / brain connect all / brain reindex / brain doctor まで通して報告して。
```

> [!NOTE]
> `brain init` は**既存ファイルを一切上書きしません**。Frontmatter のない既存の手書きノート（L0）もそのまま検索でき、`_brain/config.toml` の `[folders]` で既存のフォルダ名（例：`notes = "30-knowledge"`、複数なら `notes = ["30-knowledge", "40-projects"]`。サブフォルダも再帰で扱います）へ合わせ、`[journal] daily_path = "{YYYY}/{MM}/{YYYY}-{MM}-{DD}.md"` で既存の日誌配置も指定できます。設定を先に置いてから `brain init` を実行すると、その配置に合わせて足りないフォルダだけを作ります。

### B. 手動でインストール＆初回デモ（上から順に実行すれば 1 行も失敗しません）

```sh
sh -c "$(curl -fsSL https://raw.githubusercontent.com/Naruto-Takahashi/agent-brain/main/install.sh)"
```

ソースからビルドする場合：`cargo install --git https://github.com/Naruto-Takahashi/agent-brain`

```sh
mkdir my-brain && cd my-brain
brain init              # 骨格と標準スキル brain-reflect を生成（既存ファイルは保持）
git init
brain hooks install     # 決定論的 pre-commit ガードを設置（既存のグローバル hook も透過維持）
brain connect all       # .agents/skills/（Agent Skills 標準）と .claude/skills/ を接続
brain doctor            # 設定・フック・gitleaks・機密境界を診断

# ① 最初の決定を記録（書込と同時に索引が自動更新される）
brain note new "認証方式JWT" --type decision --tags api,auth --by agent:claude \
  --body "JWT ベースの認証を採用する"

# ② 決定が変わった：旧ノートは superseded で凍結され、新ノートが作られる
REV=$(brain read "認証方式JWT" --json | jq -r .rev)
brain supersede "認証方式JWT" --expected-rev "$REV" --title "認証方式Session" \
  --by agent:claude "HttpOnly Cookie ベースの Session 認証へ変更する"

# ③ 旧決定のキーワードで検索 → 最新の「認証方式Session」へ自動で案内される
brain find "JWT"
brain read "認証方式Session"
```

`find "JWT"` が `replaced_from: 30-notes/認証方式JWT.md` 付きで最新の Session 決定を返せば成功です（`jq` が無い場合は `brain read ... --json` の `rev` を手でコピーしてください）。

### 3. 日常のループ（人間 ＆ AI エージェント）

```sh
# 1. セッション開始時（固定出力予算・SQLite 索引経由の軽量取得）
brain brief

# 2. 検索（日本語 2-gram＋識別子、superseded な旧決定は自動で最新へ案内）
brain find "認証" "Session"
brain read "認証方式Session"

# 3. 記録・起票（人間日誌とは別ファイルに書くので競合しない）
brain capture "SQLite WAL のチューニングを調査する" --by agent:claude    # 本文は省略または `-` で stdin
brain journal add "API 認証設計メモを作成した" --by agent:claude          # --key で冪等化（capture / journal add のみ）
brain note new "API設計メモ" --type decision --tags api,auth --by agent:claude \
  --body "HttpOnly Cookie ベースの Session 認証を採用する"

# 4. 変更系はトップレベルコマンド（--expected-rev 必須。直前に `brain read --json` で rev を取得）
brain correct "API設計メモ" --expected-rev "$REV" "誤記を直した本文"
brain retract "API設計メモ" --expected-rev "$REV" --reason "方針変更"
brain mv "API設計メモ" "API設計メモv2" --expected-rev "$REV"

# 5. 代謝：inbox 整理・スキル化・機械チェックへの卒業と元ルール退役
brain reflect --prepare
brain reflect --apply --file ops.json --approve    # 承認が必要な op（graduate_check）を承認して適用
brain reflect --approve-pending                    # 承認待ちで保留された op を後から再開
```

> [!TIP]
> **反復する教訓にはタグ `--tags mistake,<topic>`**（例：`--tags mistake,sqlite`）を付けて、訂正や失敗のたびに `note new` で 1 件ずつ記録してください（再発も追記せず新しいノートにします）。同じタグが根拠 2 件以上たまると、`reflect --prepare` がスキル化・機械チェック卒業の候補として拾います。

---

## 03 ｜ 他ツールとの棲み分け・併用

既存の優秀なツールを再発明せず、強みの違う領域はそのまま借りる・併用する前提です。

| ツール | 優れている点（選ぶ理由） | `agent-brain` との違い・使い分け |
| :--- | :--- | :--- |
| [**`obsidianmd/obsidian-skills`**](https://github.com/obsidianmd/obsidian-skills) ＋ Obsidian 公式 CLI（v1.12+）<br>![stars](https://img.shields.io/github/stars/obsidianmd/obsidian-skills?style=flat-square&label=stars) | Obsidian 公式。Markdown・Bases・Canvas 記法や起動中アプリの操作を AI に正しく教える土台として最も信頼できる | **競合ではなく併用対象**。Obsidian の記法・GUI 操作は公式スキルに任せ、`brain` はヘッドレス検索・決定の世代交代・代謝・Git ガードを担う |
| [**`tobi/qmd`**](https://github.com/tobi/qmd)<br>![stars](https://img.shields.io/github/stars/tobi/qmd?style=flat-square&label=stars) | BM25＋ベクトル＋ローカル LLM リランクによる 3 層検索。キーワードを忘れても曖昧な会話文から高精度に引ける | 意味検索を最優先するなら `qmd` が最強（併用可）。`brain` は外部モデル・GPU 不要の 12 ms 日本語 2-gram 検索に、決定の世代交代と機械チェック卒業を統合している |
| [**`thedotmack/claude-mem`**](https://github.com/thedotmack/claude-mem)<br>![stars](https://img.shields.io/github/stars/thedotmack/claude-mem?style=flat-square&label=stars) | 全エージェント対応で、会話履歴を裏のワーカーが自動キャプチャ・AI 圧縮・再注入してくれる手軽さが圧倒的 | 裏のセッション記憶 DB が欲しいなら `claude-mem`。`brain` は常駐ワーカーを持たず、人間が Obsidian で直接読み書きし Git で所有する Markdown 正本を育てる |
| [**`breferrari/obsidian-mind`**](https://github.com/breferrari/obsidian-mind)<br>![stars](https://img.shields.io/github/stars/breferrari/obsidian-mind?style=flat-square&label=stars) | 朝の確認・会議ダンプ・夜のまとめまで会話駆動で回る完成度の高い Vault ワークフロー | Node 22＋`shardmind`＋`qmd`＋Obsidian 1.12 起動必須の全部入り構成に対し、`brain` は**外部ランタイム不要の単一バイナリ（6.2 MB）**で CAS・旧決定リダイレクト・機械チェック卒業＆退役をコードで強制する |
| Claude Code Auto-Memory / `/dream` | Claude Code 単体なら追加導入ゼロで記憶の保存・整理が自動で回る | 単一ツール内ならネイティブ記憶で十分。複数エージェント（Claude Code・Codex・Antigravity）で共有する決定・教訓の正本を `brain` に置くと役割分担できる |

---

## 04 ｜ 全自動で腐らず育つ仕組み

```text
  00-inbox/  ──(自動: promote_inbox)──▶  30-notes/（元の inbox は 90-local/trash/ へ安全退避）
                                         │
  根拠 2 件以上の反復教訓 ───────────────┤
                                         ▼
              ┌──────────────────────────────────────────────────┐
              │  手順 ────▶ .agents/skills/<name>/SKILL.md       │
              │             （上限キャップ One-In-One-Out 強制） │
              │                                                  │
              │  機械判定 ─▶ _brain/checks/<id>.toml             │
              │  (--approve) ＋ 元の散文ルールを superseded 退役 │
              │              ＋ 3 回目の違反は pre-commit が阻止 │
              └──────────────────────────────────────────────────┘
```

卒業した機械チェックの例（`_brain/checks/no-todo-in-decisions.toml`）：

```toml
id = "no-todo-in-decisions"
description = "decision ノートに未解決の TODO を残さない"
scope = "30-notes/"
note_type = "decision"
forbid_regex = '\bTODO\b'
evidence = ["30-notes/失敗ログ1.md", "30-notes/失敗ログ2.md"]
```

3 回目に違反するコミットをすると、`pre-commit` が自動でブロックします。

```text
✗ [custom-check:no-todo-in-decisions] 30-notes/API認証の最終決定.md: decision ノートに未解決の TODO を残さない（禁止パターン /\bTODO\b/ に一致: "TODO"）
brain check (staged): 1 件の違反でブロックしました
```

> [!IMPORTANT]
> `_brain/checks/*.toml` は純粋な Rust 正規表現と frontmatter 検査のみを許可し、**任意のシェル実行は一切禁止**しています。`brain check` は常に `HEAD` 側の定義を読むため、作業ツリー側でのチェック緩和・削除も防御されます。

---

## 05 ｜ 実測ベンチマーク

Apple Silicon 上で、**実運用の日本語知識ノート 117 件＋テストシナリオ（計 122 ノート・746 チャンク）** を投入したサンドボックス Vault での実測値です（`target/release/brain`、6.2 MB）。

| 指標 | 実測値 | 補足 |
| :--- | :--- | :--- |
| `brain reindex --full` | **77 ms** | `rusqlite` 同梱 SQLite 3.46+ / Contentless FTS5 |
| `brain brief` | **492〜632 B** | 上限 4 KB の固定出力予算・SQLite 索引経由の軽量取得 |
| `brain find`（10 クエリ） | **12〜13 ms**（SQLite p95: **2.6 ms**） | 和文 2-gram＋英語・識別子 Dual Emission |
| `brain eval`（8 ケース） | **`recall@5 = 1.0`** / **`forbid_leak = 0`** | `superseded` 自動リダイレクト・`retracted`/`90-local/` 非漏洩を含む |
| ゼロコンテキスト AI 実戦テスト | **`--help` 0 回 / `ls` 0 回** | 初見の Claude Sonnet が最新決定（Session）を特定し人間日誌無傷で完遂 |

---

## 06 ｜ フォルダ構成

フォルダはトピック分類ではなく、**書き込み権限とライフサイクル**だけで切ります。

| フォルダ | 権限 | 役割 |
| :--- | :--- | :--- |
| `00-inbox/` | Create-only | 未処理の投入口（`<ulid>.md`） |
| `10-journal/` | ハイブリッド | 人間日誌（`YYYY-MM/YYYY-MM-DD.md`、AI 書込禁止）＋ AI イベント（`events/YYYY-MM/<ulid>.md`、Obsidian Bases で統合） |
| `20-sources/` | Write-once | 外部一次情報（改変禁止、読出時はランダム Nonce `<untrusted_source>` でラップ） |
| `30-notes/` | CAS Read/Write | 永続知識・決定・進行中案件（フラット、`type: project` もここ） |
| `90-local/` | Git 除外 | `private/`・`blob/`・`trash/`・`conflicts/`（索引・コミット対象外） |
| `_brain/` | Git 管理 | `config.toml`・`checks/*.toml`・`views/*.base`・`templates/` |
| `.agents/skills/` | Git 管理 | Agent Skills 標準（`SKILL.md`）。`brain connect` で `.claude/skills/` へ接続 |

---

## 07 ｜ コマンド一覧

| コマンド | 説明 |
| :--- | :--- |
| `brain init` / `doctor` | Vault 初期化 / 設定・フック・gitleaks・機密境界の診断 |
| `brain hooks install` | 透過フック `.git/brain-hooks` の設置（既存のグローバル hook を維持） |
| `brain connect <target>` | `.agents/skills/` を `claude` / `codex` / `antigravity` / `all` へ接続 |
| `brain brief` | 固定出力予算の起動文脈＋メンテナンス待ちシグナル出力 |
| `brain reindex [--full]` | ローカル SQLite FTS5 索引の増分更新・原子的再構築 |
| `brain find <queries...>` | ランク検索（Bi-Temporal 自動リダイレクト、1,500 tok 予算。直接編集したノートも検索前に索引へ自動反映） |
| `brain read <target>` | SHA-256 `rev` 付き閲覧（外部原本は Nonce ラップ） |
| `brain capture` / `journal add` / `note new` | 安全な追記・新規作成（`capture`/`journal add` は本文を引数または `-`（stdin）、`note new` は `--body`（`-` で stdin、`---` で始めれば frontmatter 付き）と `--dir <サブフォルダ>`。`--key` 冪等は `capture`/`journal add` のみ） |
| `brain note edit <target> --expected-rev <rev> --old <前> --new <後>` | 1 か所だけの置換（frontmatter も可。一致が 0 か所・複数なら無変更で終了コード 2） |
| `brain note update` / `correct` / `supersede` / `retract` / `mv` | CAS 保護付き更新（`note` 以外はトップレベル。`--expected-rev` 必須、競合時は `90-local/conflicts/` へ退避） |
| `brain reflect --prepare` / `--apply` / `--approve-pending` | 固定出力予算の蒸留パケット出力、昇格・卒業・退役の安全適用、承認保留の再開 |
| `brain check --staged` / `--range` | 純粋関数の決定論的 Git ガード（`HEAD` ポリシー・チェック読取） |
| `brain sync [--no-push] [--message <MSG>]` | 単発の Git 同期（fetch → 取り込み前検査 → `rebase --autostash` → `check --staged` → commit → 送信範囲の全コミット検査 → 明示 refspec で push。常駐なし）。途中停止・detached HEAD・事前ステージでは何もせず停止。rebase 競合は取り込み前に戻し、未コミット変更の再適用が競合した場合も取り込み前の HEAD と変更へ戻す（戻せないときは復旧用の HEAD・stash の OID を表示） |
| `brain lint` / `eval` | 助言チェック / `golden.jsonl` による検索品質回帰ゲート |

すべてのコマンドが `--json`（`schema_version: 1`）に対応しています。

---

## 08 ｜ 開発・ドキュメント

```sh
nix develop -c sh -c 'cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test'
```

- [アーキテクチャ概要](docs/architecture.md)
- [設計判断記録（ADR）](docs/adr/)
  - [ADR-0001: Rust 単一バイナリと外部配布モデル](docs/adr/0001-rust-single-binary-and-external-distribution.md)
  - [ADR-0002: ライフサイクル 5 フォルダとハイブリッド日誌](docs/adr/0002-lifecycle-folders-and-hybrid-journal.md)
  - [ADR-0003: 日本語 2-gram FTS5 と後置 Embedding 戦略](docs/adr/0003-japanese-2gram-fts5-and-deferred-embeddings.md)
  - [ADR-0004: 純粋関数 pre-commit ゲートと最小承認オートコア](docs/adr/0004-pure-staged-guard-and-autonomous-core.md)
- [コントリビュートガイド](CONTRIBUTING.md) · [セキュリティポリシー](SECURITY.md) · [変更履歴](CHANGELOG.md)

---

## 09 ｜ ライセンス

[MIT](LICENSE)
