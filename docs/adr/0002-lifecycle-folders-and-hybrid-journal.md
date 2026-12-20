# ADR-0002: ライフサイクル 5 フォルダとハイブリッド日誌

- **Status**: Accepted
- **Date**: 2026-12-21

## Context
従来の Obsidian 外部脳では、(1) トピック別フォルダの爆発と置き場所の迷い、(2) 人間と複数 AI エージェント・スマホが同じ日誌ファイル（`YYYY-MM-DD.md`）へ同時追記することによる同期コンフリクトや編集中のカーソル飛び、(3) プロジェクト完了時のファイル移動によるリンク切れ、が破綻の定番原因となっていた。

## Decision
1. **フォルダは「ライフサイクルと変更権限」だけで 5 つに固定**する：`inbox/`（Create-only）、`journal/`（時系列）、`notes/`（完全フラット、`type: project` もここに含める）、`sources/`（Write-once 不変原本）、`local/`（Git 除外）。連番プレフィックスは廃止し、`_brain/config.toml` でフォルダ名を差し替え可能にする。
2. **ハイブリッド日誌（1 ファイル 1 書き手）**を採用する：
   - 人間専用の日次ノート（`journal/YYYY-MM/YYYY-MM-DD.md`）への AI・ボット書込を禁止する。
   - AI・ボット・CLI ログは `journal/events/YYYY-MM/<ulid>.md` に 1 エントリ 1 ファイル（Create-only、`date: YYYY-MM-DD` 必須）で書く。
   - Obsidian では日次ノート末尾に `![[_brain/views/daily-events.base]]`（`type == "event" && date == date(this.file.basename)`）を埋め込んで 1 画面統合する。
3. **Obsidian Properties 互換**：`created`/`updated` は厳密性のため TZ 付き ISO-8601（Obsidian 上は Text 扱い）とし、Bases の日付フィルタ・並べ替えには `Date` 型（`YYYY-MM-DD`）の `date`/`effective`/`verified_at` を用いる。

## Consequences
- **Positive**: 複数端末・スマホ・並列ボットの同時追記コンフリクトが構造的にゼロになる。人間が Obsidian で日誌を書いている最中に AI がファイルを書き換える事故が消え、案件完了時のリンク切れも起きない。
- **Negative**: `journal/events/` に小ファイルが蓄積するため、年月サブディレクトリ（`YYYY-MM/`）で物理分割してファイルエクスプローラの負荷を抑える。
