# `agent-brain` Stage 2 確定仕様：引く・渡す（Retrieve & Context Delivery）

> Claude Opus 5.5 / Codex `gpt-6.3-astra` / Gemini 4 Neon の 3 モデル設計（SQLite 3.53 実機検証含む）を統合した確定仕様。

---

## 1. ハイブリッド索引（日本語 2-gram ＋ 英数字・識別子）

- **格納先**：`$XDG_CACHE_HOME/agent-brain/<vault-hash>/index.db`（権限 `0700`/`0600`、不可時のみ `.brain/index.db`）。`sources/` は同型の別 DB（`sources.db`）に分離し、通常検索の IDF・候補枠・関連件数に外部原本が混入しないようにする。
- **正規化（索引・クエリ共通の純 Rust 関数）**：
  1. `NFKC` 正規化（全角英数・半角カナ・互換漢字を統一）＋ `camelCase` 分割後に小文字化。
  2. **和文（CJK 連続ラン）**：記号・改行を跨がず **2-gram 空白区切り＋終端ユニグラム** を**索引側のみ**へ展開（例：`交通費精算` → `交通 通費 費精 精算 算`）。クエリ側は 2 文字以上なら終端ユニグラムを付けず bigram 列フレーズ検索（例：`交通` → `"交通"`）、1 文字なら `c*` 前方一致で 100% 拾える。
  3. **英語・コード識別子**：語全体＋分割パーツの Dual Emission（例：`getUserName` → `getusername get user name`）。FTS5 トークナイザは `tokenize='unicode61 remove_diacritics 0 tokenchars "_"'` を明示する。
  4. **クエリ保護**：生の FTS5 構文は一切通さず、アプリ側で引用・バインドして生成する。ゼロヒット時は段階緩和（L0 厳密フレーズ → L1 bigram AND → L2 語 OR + メタ一致必須 → L3 `names` 編集距離 ≤ 1）し、緩和したことをカードに明示する。
- **チャンク構造**：Markdown AST（`pulldown-cmark`）で H1〜H3 の見出し節に分割（コードフェンス内 `#` は無視、長節は段落境界で分割）。`title / aliases / tags` はメタ専用行（`sec_0`）のみに格納し、長文ノートの重複ブーストを防止。FTS5 は `content='', contentless_delete=1`（SQLite 3.43+、`rusqlite bundled` で保証。`columnsize=0` 禁止、部分 UPDATE 禁止・DELETE+INSERT で統一、スニペット抽出は Rust 側で `chunks` 原文から行う）。
- **更新・並行性・暴走防止**：単独 writer（OS 排他ロック）が `mtime + size` Fast Path → 不一致のみ `sha256` で差分更新。索引暴走（CPU 張り付き）を防ぐため、1 ファイルサイズ上限（既定 2MB）および 1 回の増分処理上限・停止条件を設ける。検索は `mode=ro` で実行し暗黙の再索引や書き込みを行わず、出力直前に現物の役割・状態・`rev` を照合する。全再構築は別 DB で `integrity_check`＋`chunks` 件数照合後に原子的置換し、定期的に `optimize` を実行する。

---

## 2. ランキング・グラフ・Bi-Temporal 解決

- **ノート集約と RRF**：チャンク単位で検索し、ノート単位で集約（最良節＋次点節ポインタ）。BM25 生スコアは小規模コーパスで尺度が崩れるため、**複数クエリ（LLM クエリ展開）× チャネル（メタ／見出し／本文・名前完全一致・タグ・将来 Embedding）の順位ベース RRF**（$\sum \frac{a_q b_c}{60 + r}$）で統合し、状態・鮮度係数を掛け算で載せる。同順位は決定論的タイブレーク（`uid` 等）。
- **1-hop グラフ**：本体ランキングに混ぜず、字句検索上位 3 件を種にハブ減衰付きで **別枠 `related`（最大 2〜3 件）** に根拠辺付きで添える。
- **Bi-Temporal & 安全**：
  - 通常検索は `active`（1.0）・`draft/L0`（0.65）を対象とし、`archived` / `retracted` / 期限切れ / 未来発効は除外。
  - 旧名・旧版にヒットした `superseded` ノートは最新 `active` 後継へリダイレクトし、`replaced_from` として併記（循環・分岐は `ambiguity` として自動一本化しない）。
  - `sources/` は `--scope all` 明示時のみ検索し、`brain read` 時は `<untrusted_source path="...">...</untrusted_source>` で囲う。

---

## 3. 固定予算の 3 段階開示（Progressive Disclosure）

| 段階 | コマンド | 固定予算 | 中身 |
| :--- | :--- | :--- | :--- |
| **Tier 0** | `brain brief`（起動時） | **3KB（上限 4KB）** | 現在地、進行中案件、メンテ待ち 5 行、想起プロトコル |
| **Tier 1** | `brain find <q1> [q2...]` | **1,500 tok** | 根拠スニペット付きカード（最大 10 件）＋ `related`（最大 3 件） |
| **Tier 2** | `brain read <id> [--section]` | **3,000 tok** | 必要な見出し節または全文（溢れたら続きを引くコマンドを 1 行提示） |

---

## 4. 自発的想起・評価ループ（`brain eval`）・将来拡張

- **自発想起**：`brain brief` 末尾のプロトコル＋CLI 出力の自己記述を標準とし、`UserPromptSubmit` Hook はオプトイン（効果は `eval` で検証）。
- **評価・回帰試験（`brain eval`）**：利用ログ（検索→閲覧→引用）と `brain correct` の訂正事例から `golden.jsonl` を蓄積し、`recall@5`・`forbid-leak = 0`（`local/` や `retracted` 非混入）・`p95`・自発想起率を定量計測する。
- **Embedding プラグイン境界**：コアを汚さず、RRF の 1 検索チャネル（外部バイナリ／サブプロセス JSON 契約）として後から差し込める設計とし、`brain eval` で語彙ズレが実証された領域だけ有効化する。
