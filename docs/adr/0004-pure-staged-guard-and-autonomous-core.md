# ADR-0004: 純粋関数 pre-commit ゲートと最小承認オートコア

- **Status**: Accepted
- **Date**: 2026-12-21

## Context
「AI にルールを守らせる」ために暦依存の `lint --strict`（90 日未更新の `STALE` や 30 日超 `TRASH`）を `pre-commit` に入れると、何も変更していなくても日付経過だけで全コミットと自動同期が停止する。また、`gitleaks` 不在時に無条件 fail-closed にすると初心者が初回コミットで詰んで `--no-verify` を覚えてしまう。さらに、すべての知識整理に人間の事前承認を要求すると「いちいち承認が面倒で開かなくなる」という実運用上の摩擦が生じる。

## Decision
1. **「止める検査」と「知らせる検査」を完全分離する**：
   - `brain check --staged`（`pre-commit`）および `brain check --range`（CI）は Git index / `HEAD` のみを読む**純粋関数**とし、決定論的な違反（機密・禁止パス・原本改変・イベント削除・壊れた YAML・重複 ULID・`AGENTS.md` 予算超過）のみをブロックする。
   - ポリシーと `gitleaks` 設定は作業ツリーではなく **`HEAD` から読み込み**、同時緩和による迂回を封じる。Rust 内蔵シークレットスキャナを常時実行し、`gitleaks` 不在時の挙動は `_brain/config.toml`（既定 `warn`）で明示する。
   - 暦依存・Vault 全体の健全性は `brain lint`（助言）に分離する。
2. **「全自動で腐らず育つ」ための最小承認モデル**：
   - 人間日誌と原本（`sources/`）を構造的に保護した上で、日常的な Inbox 仕分け・要約補完・知識ノート起票は自動適用（Git でいつでも `revert` 可能）に寄せる。
   - 人間確認はルール・設定の改変や破壊的統合（Level C）のみに限定し、Rust 側で物理的に分離する。

## Consequences
- **Positive**: 暦経過や環境差で日常のコミット・同期が止まる事故を根絶しつつ、機密流出・原本破壊・ルール暴走を機械的に防げる。人間のレビュー負荷も最小化される。
- **Negative**: 既存グローバル `core.hooksPath` との共存や `--no-verify` 迂回への備えが必要になるため、`brain hooks install` の透過ディスパッチャと CI の `--range` 検査を組み合わせる。
