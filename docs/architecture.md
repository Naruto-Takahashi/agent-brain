# `agent-brain` (CLI: `brain`) Architecture

> **Core Value**: 「全自動で腐らず育つ外部脳を、導入コスト限りなくゼロで提供する」
> `brain` CLI の書き先を人間が書いたもの（人間日誌・原本）から分離し、Git 履歴（コミット済み分）とローカル退避（`90-local/trash/`）から戻せる状態を保った上で、AI が裏で整理・蒸留・検索して「次回ちゃんと覚えている」体験を実現する。最終防衛線は CI の `brain check --range`。

---

## 1. 不変原則（Invariants）
1. **Markdown が唯一の正本（SSOT）**：SQLite 索引・生成ビューはいつでも削除・再構築できる派生物。
2. **1 ファイル 1 書き手（Single Writer per File）**：複数主体が同じファイルへ同時追記する経路を構造的に消す。
3. **強制は全員が通る通り道で行う**：`brain` CLI・決定論的 `pre-commit`・CI で不変条件を守り、自然言語は固定予算内に抑える。
4. **人間の入力に寛容、AI の出力に厳格（Postel の法則）**：Frontmatter 無しの手書きメモ（L0）を非破壊許容し、AI 書込は厳格スキーマを通す。
5. **出力コストをノート数 N に比例させない**：起動文脈・検索カード・メンテナンスパケットの**出力量**は固定予算で頭打ちにする（索引更新などの処理時間は増分で抑えるが、N に対して厳密に一定とは主張しない）。

---

## 2. ディレクトリ構造（5 ライフサイクルフォルダ）

フォルダはトピック分類ではなく**変更権限とライフサイクル**だけで切る（既定名は Obsidian のサイドバーで情報の流れ順に並ぶ 10 刻みの連番 `00-inbox`→`10-journal`→`20-sources`→`30-notes`→`90-local`。`_brain/config.toml` の `[folders]` で名前差し替え可能で、無番号の `inbox` 等を明示指定した既存 Vault もそのまま動く。予約禁止パスは新旧両方の `90-local/`・`local/` を含む）。

```text
vault/
├── 00-inbox/             # [Create-only] 未処理投入口。1入力1 ULIDファイル (<ulid>.md)
├── 10-journal/           # [ハイブリッド日誌]
│   ├── YYYY-MM/YYYY-MM-DD.md          # 人間専用（AI書込禁止）。末尾に Bases 埋め込み（[journal] daily_path で書式変更可）
│   └── events/YYYY-MM/<ulid>.md       # AI・ボット・CLI専用（Create-only 不変）
├── 20-sources/           # [Write-once 不変] 外部一次情報・添付 (_files/)。本文改変禁止
├── 30-notes/             # [CAS Read/Write] 永続知識・案件（type: project もここ。サブフォルダ可）
├── 90-local/             # [Git除外] private/・blob/・trash/（Strict モードでは Vault 外）
├── _brain/               # [Git管理・Obsidian可視] config.toml, checks/*.toml, views/*.base, templates/
├── .agents/skills/       # [Git管理] Agent Skills 正本（<name>/SKILL.md）。.claude/skills/ は symlink（Git除外）
└── .brain/               # [Git除外・Obsidian不可視] engine.lock, idempotency, locks, tmp
```

既存 Vault への移動ゼロ移行のため、`folders.notes` は単一文字列または配列（例：`["30-knowledge", "40-projects"]`）を受け付ける。全要素とその配下（再帰）が `notes` 役割となり、`brief`・`reflect`・索引・`lint`・タイトル解決はすべて全要素を走査する。新規ノート（`note new`・`promote_inbox`）は先頭要素へ（`note new --dir` で notes 配下のサブフォルダを指定可）、`supersede`・`mv` の後継は旧ノートと同じフォルダへ作る。タイトル解決は各要素の直下を優先し、無ければ配下を再帰探索して、同名が複数あれば候補を列挙して曖昧エラーにする。各要素は他フォルダ・互いと同一または親子関係にできない。人間日誌の配置は `[journal] daily_path`（`folders.journal` 相対、`{YYYY}`・`{MM}`・`{DD}` を展開、既定 `{YYYY}-{MM}/{YYYY}-{MM}-{DD}.md`）で変更できる。

---

## 3. Frontmatter スキーマ ＆ Bi-Temporal

Obsidian Properties / Bases 互換の**フラット YAML**のみを使用（空配列・空キーは書かない、`title` キーは持たずファイル名が正本）。
- **L0**：Frontmatter 無し（手書きメモ。そのまま検索・許容、勝手に書き換えない）。
- **L1**：`id`（26 文字 ULID）＋ `created`（TZ 付き ISO-8601。Obsidian 上は Text 扱い）。
- **L2**：`type` (`note|project|event|source|capture|decision`)、`status`、`date`（`event` 必須の `YYYY-MM-DD` Date 型：Bases 式 `type == "event"` かつ日誌の `date` プロパティ（無ければファイル名）との照合用）、`effective` / `until`（半開区間）、`verified_at` / `review_after`（SQLite 動的 STALE 算出）、`supersedes` / `superseded_by`（`"[[Vault相対パス|タイトル]]"` 形式。別ルート・別階層の同名と区別する。旧形式 `"[[タイトル]]"` は一意に解決できる場合のみ追従）、`aliases`、`tags`、`sources`、`project`、`by`。
- **部分更新**：`note edit` は、ファイル全体で 1 か所だけに一致する文字列を `rev` 照合付きで置換する（0 か所・複数一致、frontmatter の破損、`id` の変更は無変更で拒否）。frontmatter の 1 項目も同じ方法で変える。
- **更新・時間軸**：`correct`（誤記訂正）・`supersede`（現実の変化による世代交代、旧ノートを `status: superseded` 凍結）・`retract`（撤回）を明確に分離。

---

## 4. 検索・配信（Retrieval & Progressive Disclosure）

- **格納先**：`$XDG_CACHE_HOME/agent-brain/<vault-hash>/index.db`（不可時は `.brain/index.db`）。外部原本 `20-sources/` は同型の別 DB（`sources.db`）へ分離し、通常検索の IDF や候補枠へ混入させない。
- **ハイブリッド索引**：`rusqlite`（`bundled`）内蔵 SQLite 3.43+ の Contentless FTS5（`content='', contentless_delete=1`）。
  - 和文連続ラン：NFKC 正規化 → **2-gram 空白区切り＋終端ユニグラム（索引側のみ）**。2 文字以上は bigram フレーズ、1 文字は `c*` 前方一致。
  - 英語・識別子：`camelCase` / `snake_case` を語全体＋分割パーツで Dual Emission。
  - チャンク：Markdown AST で H1〜H3 見出し節分割（メタは `sec_0` のみ）。
- **ランキング・グラフ**：複数クエリ（LLM クエリ展開）× チャネルの**順位ベース RRF**＋状態・鮮度係数。1-hop `[[wikilink]]` グラフは本体に混ぜず別枠 `related`（最大 3 件）。`superseded` は最新 `active` 後継へリダイレクト＋`replaced_from` 併記。
- **固定予算 3 段階開示**：Tier 0 `brief`（目標 3KB / 上限 4KB）→ Tier 1 `find`（1,500 tok カード）→ Tier 2 `read --section`（3,000 tok）。
- **索引の鮮度**：`find` は検索の直前に `mtime + size` を索引と突き合わせ、エディタなど CLI を通さない編集があれば増分更新してから検索する（差分が無ければ書かない。Markdown の変更や中断操作の復旧はしない）。ロック競合などで更新できなければ、古い索引で検索したうえで「索引が古い」と警告する。
- **ゼロヒット時の緩和**：全語の一致が無く一部の語・似た名前だけで拾った段階（L2・L3）は最大 5 件に絞り、「すべての語に一致するノートはありません」と明示する。文章での検索はこの段階で当たることが多いため、`recall@5` を下げない件数にしている。
- **評価（`brain eval`）**：`golden.jsonl` で `recall@5`・`forbid-leak = 0`・`p95` を計測。Embedding プラグインはこの指標で必要性が実証された領域のみ将来追加。

---

## 5. 蒸留・代謝（Distill & Metabolize）

- **基本はオート、安全は CLI の書き先分離と Git で担保**：`brain` CLI は人間日誌と原本（`20-sources/`）へ書かず、日常的な Inbox 仕分け・要約補完・知識ノート起票は自動適用する。コミット済みの変更は 1 コミット単位で `git revert` でき、削除相当の操作は `90-local/trash/` へ退避される。人間が直接編集した場合などの改変は `pre-commit` と CI の `brain check --range`（最終防衛線）で検出する。
- **4 段パイプライン（Prepare → Propose → Stage → Apply）**：
  - `Prepare`（Rust・O(Δ log N)）：増分シグナル表から固定予算の凝縮パケットを生成（出力は固定予算。入力は増分シグナルのみを走査し、索引経由で軽量に取得する）。
  - `Propose`（任意の LLM）：パケットのみを読み、構造化 op 提案を出力。
  - `Stage / Apply`（Rust 側物理強制）：ルール・設定改変や破壊的統合（Level C）のみ人間確認へ分離。
- **実装（Phase 3）**：`brain reflect --prepare` が固定予算パケット（未処理 inbox・反復シグナル・現行スキル・現行チェック）を出し、`brain reflect --apply` が op を全件検証してから適用する。
  - `promote_inbox`（日常オート）：`30-notes/` へ起票し、原本を `90-local/trash/inbox/` へ退避。
  - `promote_skill` / `retire_skill`（昇格と退役の対）：`.agents/skills/<name>/SKILL.md`（Agent Skills 標準、SSOT）。根拠 2 件以上、`[limits] max_skills` を超える昇格は同一バッチの退役が必須（One-In-One-Out）。
  - `graduate_check`（Level C）：`--approve` 無しでは `pending_approval`。承認時に `_brain/checks/<id>.toml` を作り、元ルールノートを `status: superseded` ＋ `graduated_to` で凍結（増やすと減らすの対）。
- **記録の契機**：`brief` の想起プロトコルと Vault の `AGENTS.md` が「訂正されたとき・失敗に気づいたとき」に `mistake,<主題>` ノートを 1 件残すよう案内する。シグナルはノート（パス）単位で数えるため、再発は追記せず新しいノートにする。`journal add` は他に残らない出来事だけに使う。
- **便乗トリガー**：`brain brief` の「メンテナンス待ち」が未処理 inbox と反復シグナルを検知して `reflect --prepare` を案内する（常駐デーモンなし）。
- **接続**：`brain connect <claude|codex|antigravity|all>` が `.agents/skills/` を正本に、Claude 向けには `.claude/skills/<name>` への相対 symlink を張る（symlink はコミット不可のため `.gitignore` に追加）。

---

## 6. ガード・安全境界（Govern & Guard）

- **止める検査（`brain check --staged` / `--range`）**：Git index と `HEAD` のみを読む純粋関数。ポリシーと `gitleaks` 設定は **`HEAD` から読取**（作業ツリー設定による迂回を遮断）。Rust 内蔵シークレットスキャナ常時実行＋`gitleaks git --pre-commit --staged --redact`、禁止パス（旧新和集合・大小文字・非通常モード）、原本・イベント改変/削除、壊れた YAML、重複 ULID、`AGENTS.md` バイト予算をブロック。
- **宣言的チェック（`_brain/checks/*.toml`）**：卒業した教訓を `forbid_regex`／`require_frontmatter` の純粋な構造検査として `check` が実行し `custom-check:<id>` でブロックする（シェル実行なし）。定義は `HEAD` 側（初回は candidate）から読み、削除・緩和は保護設定と同じく明示承認が必要。
- **知らせる検査（`brain lint`）**：暦依存の陳腐化・肥大化・リンク切れ等を報告（コミットは止めない）。`_brain/templates/` 配下のテンプレートは検査対象外（リンク先としては数える）。`check` もテンプレートの frontmatter 構文・ID 重複だけを免除し、機密・禁止パス等は検査する。
- **単発同期（`brain sync`）**：常駐せず 1 回だけ実行する。不変条件は「push される OID は、送信範囲の全コミット（未 push の既存コミット、空の宛先なら全履歴）を直前に `check` の範囲検査で通過したものだけ」で、宛先は明示リモート＋完全修飾 refspec（`<oid>:refs/heads/<dest>`、タグ追従なし）。手順は `fetch --prune` → 既定ブランチ（`<remote>/HEAD`）・upstream の確認 → 取り込み前検査（上流の禁止パスは終了コード 1、ローカルの未追跡・無視ファイルとの衝突は 3）→ `rebase --autostash <fetched-oid>` → `add -A`（`.brain/` 除外）→ プロセス内 `check --staged` → 通常コミット → 送信範囲検査 → push。途中停止状態（sequencer 含む）・detached HEAD・事前ステージでは無変更で 3。rebase 競合は abort、autostash 再適用の競合は取り込み前の HEAD に戻して退避を再適用（戻せなければ復旧用 OID を表示）。fetch 失敗は stderr と種別を残してローカルコミットまで進め 4。既存索引は終了経路を問わず増分更新。Vault 単位ロック（`.brain/sync.lock`）は `brain sync` 同士だけを直列化する。
- **フック設置（`brain hooks install`）**：`.git/brain-hooks/` 透過ディスパッチャ（既存グローバル `core.hooksPath` へ全フック転送＋再入防止＋`brain` 絶対パス焼込）。
- **機密隔離 2 モード**：Standard（`90-local/private/`＝誤コミット防止）と Strict（Vault 外ディレクトリ＝真の隔離）。
- **インジェクション保険**：`20-sources/`・`00-inbox/` 読出時はランダム Nonce 両側照合 `<untrusted_source nonce="...">...</untrusted_source nonce="...">` でラップ。

---

## 7. 意思決定記録（ADR）
設計判断の背景とトレードオフは [`docs/adr/`](./adr/) に記録している。
- [ADR-0001: Rust 単一バイナリと外部配布モデル](./adr/0001-rust-single-binary-and-external-distribution.md)
- [ADR-0002: ライフサイクル 5 フォルダとハイブリッド日誌](./adr/0002-lifecycle-folders-and-hybrid-journal.md)
- [ADR-0003: 日本語 2-gram FTS5 と後置 Embedding 戦略](./adr/0003-japanese-2gram-fts5-and-deferred-embeddings.md)
- [ADR-0004: 純粋関数 pre-commit ゲートと最小承認オートコア](./adr/0004-pure-staged-guard-and-autonomous-core.md)
