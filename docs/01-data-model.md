# `agent-brain` Stage 1 確定仕様：データモデル ＆ 入れる・書く（Capture / Write）

> Claude Opus 5.5 / Codex `gpt-6.3-astra` / Gemini 4 Neon の 3 モデル完全ゼロベース設計を統合した確定仕様。

---

## 1. 不変条件（Invariants）
1. **Markdown が唯一の正本（SSOT）**：SQLite DB や生成ビューはいつでも削除・再構築できる派生物。
2. **1 ファイル 1 書き手（Single Writer per File）**：複数主体が同じファイルへ同時追記する経路を構造的に消す。
3. **フォルダは「ライフサイクルと変更権限」だけで切る**：トピック分類は `tags` と `[[wikilink]]` のみ。
4. **人間の入力に寛容、AI の出力に厳格（Postel の法則）**：Frontmatter 無しの人間メモ（L0）をそのまま受け入れ、読み取り時に勝手に書き換えない。
5. **知識は上書きで消さず、時間軸で置き換える**：`correct`（誤記訂正）・`supersede`（現実の変化による世代交代）・`retract`（撤回）を区別し、旧版を凍結保存する。

---

## 2. ディレクトリ構造（5 ライフサイクルフォルダ ＋ 設定・キャッシュ分離）

```text
vault/
├── inbox/                # [Create-only] 未処理投入口。1入力1 ULIDファイル (<ulid>.md)
├── journal/              # [ハイブリッド日誌]
│   ├── YYYY-MM/YYYY-MM-DD.md          # 人間専用（AI書込禁止）。末尾に Bases 埋め込み
│   └── events/YYYY-MM/<ulid>.md       # AI・ボット・CLI専用（Create-only 不変）
├── notes/                # [CAS Read/Write] 永続知識・案件（完全フラット、type: project もここ）
├── sources/              # [Write-once 不変] 外部一次情報・添付 (_files/)。本文改変禁止
├── local/                # [Git除外] private/・blob/・trash/（機密は strict なら Vault 外）
├── _brain/               # [Git管理・Obsidian可視] config.toml, schema.toml, views/*.base, templates/
└── .brain/               # [Git除外・Obsidian不可視] index.db (既定は $XDG_CACHE_HOME 優先), locks/, tmp/
```

- 連番プレフィックス（`00-` 等）は廃止し、`_brain/config.toml` の `[folders]` で役割→フォルダ名を差し替え可能にする。
- `projects/` フォルダは作らず、`notes/` 内の `type: project`（`status: active|paused|done|dropped`）＋他ノートの `project: "[[案件名]]"` で表現する（完了時のファイル移動・リンク切れを根絶）。

---

## 3. Frontmatter スキーマ・ID・リンク・Bi-Temporal

### 3.1 3 段階正規化レベル（Obsidian Properties / Bases 完全互換のフラット YAML）
- **L0（素のメモ）**：Frontmatter 無し。そのまま許容・検索可能（DB 上で仮想参照、ファイルは触らない）。
- **L1（刻印済み）**：`id`（ULID）＋`created`（ISO-8601 TZ 付き）のみ。
- **L2（完全スキーマ）**：値が空のキーは書かない。`title` キーは持たない（ファイル名が正本）。

```yaml
---
id: 01JFZ8Q3K7ZM4T2V9XWB6N1C5D   # 26文字 ULID（不変の錨）
type: note                       # note | project | event | source | capture | decision
aliases: ["旧タイトル"]           # 任意：リネーム時の旧タイトル保持にも利用（空ならキー省略）
tags: [rust, sqlite]             # 任意：主題分類（空ならキー省略）
status: active                   # note: draft|active|superseded|retracted|archived
                                 # project: active|paused|done|dropped
date: 2026-12-21                 # event 必須：Vault TZ 固定の暦日 (Obsidian Date 型・Bases フィルタ用)
created: 2026-12-21T09:12:33+09:00   # 記録時刻 (TZ 付き ISO-8601。Obsidian 上は Text 型として扱う)
updated: 2026-12-21T09:12:33+09:00
effective: 2026-12-01            # 有効時刻の開始 (Date 型 YYYY-MM-DD、半開区間 [effective, until))
verified_at: 2026-12-21          # 最終現実照合日 (Date 型 YYYY-MM-DD、SQLite 動的 STALE 判定の起点)
supersedes: ["[[旧ノート]]"]      # 任意：置換元（リンクは常に "[[タイトル]]" 文字列）
superseded_by: "[[新ノート]]"     # 任意：置換先
sources: ["[[sources/...]]"]     # 任意：根拠原本
project: "[[案件名]]"            # 任意
by: human                        # human | agent:<name> | bot:<name>
---
```

- **Obsidian Properties / Bases 互換**：TZ 付き ISO-8601（`created`/`updated`）は厳密な同期・時系列記録のため維持し（Obsidian 上は Text 扱い）、Bases の日付フィルタ・ソートには必ず `Date` 型（`YYYY-MM-DD`）の `date` / `effective` / `verified_at` / `review_after` を使用する。空配列・空値のキーはファイルへ書き出さない。
- **動的 STALE**：陳腐化は Git ノイズを避けるため SQLite の派生ビューで動的算出する（`review_after` 超過または `verified_at` からの type 別 TTL 超過）。
- **リネーム耐性**：本文・プロパティのリンクは Obsidian 標準の `[[タイトル]]` を使い、SQLite は ULID ベースでグラフ追跡する。CLI リネーム（`brain mv`）時は旧タイトルを `aliases` に残すか一括更新する（凍結された `sources/` への一括書き換えは禁止）。

---

## 4. 書き込み・競合根絶モデル
1. **Append-Only シャーディング**：`inbox/<ulid>.md` と `journal/events/YYYY-MM/<ulid>.md` は常に新規作成（`--key` による冪等再送対応：発行元別キーと入力ハッシュを記録し、同一入力は既存 ID を返し、異内容は競合エラー）。複数端末・スマホ・並列ボットの同時書き込み競合が原理的にゼロ。
2. **ハイブリッド日誌統合**：Obsidian では人間日誌テンプレート末尾に `![[_brain/views/daily-events.base]]` を埋め込み、フィルタ式 `type == "event"` かつ `date == date(this.file.basename)`（`date` は event 必須の `YYYY-MM-DD`）で当日イベントを 1 画面表示。CLI は `brain journal show YYYY-MM-DD` で統合出力。
3. **可変ノートの CAS 楽観ロック（Phase 2 で更新解禁）**：Phase 1 の `brain note` は新規作成専用とする。Phase 2 で `brain read --json`（ファイル全体 SHA-256 `rev` を返却）と同時に更新を解禁し、`--expected-rev`＋OS ロック（`flock`）＋原子的置換（同一 FS 内 temp→rename）を必須とする。不一致時は上書きせず `local/conflicts/` へ退避する。
4. **`correct` / `supersede` / `retract`**：誤記訂正は同一ノート更新（または同 `effective` 改訂）、現実の変化は新ノート生成＋旧ノートを `status: superseded` 凍結＋`superseded_by` 付与（旧 `until` を新 `effective` に一致）、撤回は `status: retracted`。
