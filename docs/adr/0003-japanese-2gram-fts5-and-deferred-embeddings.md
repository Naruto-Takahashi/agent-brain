# ADR-0003: 日本語 2-gram FTS5 と後置 Embedding 戦略

- **Status**: Accepted
- **Date**: 2026-12-21

## Context
数千〜数万の日本語・英語・コード識別子混在 Markdown ノートを、外部ランタイム・巨大モデル DL なしで高速に検索したい。実機検証の結果、SQLite FTS5 の `trigram` トークナイザは 3 文字未満の日本語語彙（「論文」「設計」「精算」等）が MATCH 0 件で破綻することが判明した。また、初回から重いローカル GGUF Embedding モデルを必須にした先行ツールは、導入摩擦と保守負荷で離脱を招いている。

## Decision
1. **アプリ側前処理による和文 2-gram＋終端ユニグラム ＆ 英語識別子 Dual Emission** を採用し、`rusqlite bundled` 内蔵の Contentless FTS5（`content='', contentless_delete=1`）に格納する。
   - 索引側のみ CJK 連続ラン末尾に 1 文字ユニグラムを付与することで、2 文字語は bigram フレーズ、1 文字語は `c*` 前方一致で 100% 捕捉する。
   - 英語・識別子は `camelCase`/`snake_case` を語全体＋分割パーツで二重出力する。
2. **クエリ展開は呼び出し側 LLM に委ね、Rust 側は順位ベース RRF で統合**する（小規模コーパスで尺度が崩れる生 BM25 の加算は行わない）。1-hop グラフはノイズ防止のため別枠 `related`（最大 3 件）へ分離する。
3. **`sources/`（外部原本）は別 DB（`sources.db`）へ分離**し、通常検索の IDF と候補枠を汚染しない。
4. **Embedding は v1 コア必須にせず、`brain eval`（`golden.jsonl`）で語彙ズレが実測された段階で任意プラグインとして後置導入**する。

## Consequences
- **Positive**: 形態素解析辞書や数百 MB のモデル DL なしで、導入直後から日本語 2 文字語・1 文字語・コード識別子をミリ秒台で検索できる。
- **Negative**: 純粋な意味的言い換え（語彙の重なりゼロ）は呼び出し側 LLM のクエリ展開に依存する。これは `brain eval` で継続計測し、必要時に RRF の 1 チャネルとして Embedding を差し込める境界を保つ。
