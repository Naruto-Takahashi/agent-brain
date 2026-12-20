# `agent-brain` (CLI: `brain`) アーキテクチャ概要

## コンセプト
> **「GitHub からクローンしたそばから動き出し、複数ベンダーの AI エージェント（Claude Code / Codex / Antigravity 等）と数千〜数万ノート規模まで使い続けても腐らず、ユーザーがあまり意識しなくても磨かれ続ける『きれいなコア』の Obsidian 外部脳エンジン」**

## 3 つの不変原則
1. **Markdown が唯一の正本（SSOT）**：SQLite 索引・生成ビューはすべて捨てて再生成可能な派生物。
2. **強制は全員が通る通り道で行う**：`brain` CLI・決定論的 `pre-commit`・CI で不変条件を守り、自然言語は固定予算内に抑える。
3. **コストをノート数 N に比例させない**：起動文脈も週次メンテナンスも固定予算＋優先度キューで頭打ちにする。

## 言語・配布の確定仕様（Domain 1）
- **実装言語**：Rust 単一バイナリ（`rusqlite` `bundled` feature で最新 SQLite 3.43+ と FTS5 を静的リンク内包）。外部ランタイム（Python / Node / Bun / 常駐デーモン）ゼロ。
- **配布構造**：公開リポジトリ `Naruto-Takahashi/agent-brain` がエンジンの唯一の正本。`cargo-dist`（または退避路として素の GitHub Actions マトリクスビルド：`macos-15` / `macos-15-intel` / `ubuntu-24.04` / `ubuntu-24.04-arm` + `zigbuild`/`musl`）で自動ビルドし、Homebrew Tap・Shell インストーラー・GitHub Releases で配布。
- **Vault との分離**：ユーザーの Vault（private Git リポジトリ）は純粋な Markdown＋設定（`_brain/config.toml`）のみを持ち、バイナリ自体は含めない。フック設置時にバイナリの絶対パスを記録（GUI PATH 対策）し、`.brain/engine.lock` でバージョンを照合する。
- **ユーザー体験の核**：技術用語ではなく「人間日誌は絶対に汚さず、AI だけが裏で代謝して次回思い出す（墓場にならない・消さないでと祈らなくてよい）」導入ゼロ摩擦の体験を提供する。

## 詳細仕様（4 ドメイン）
1. [01-data-model.md](./01-data-model.md) — 5 ライフサイクルフォルダ、ハイブリッド日誌（人間日誌×ULIDイベント＋Bases）、フラット YAML＋Bi-Temporal、CAS 楽観ロック
2. [02-retrieval.md](./02-retrieval.md) — 和文 2-gram＋終端ユニグラム・英語識別子 Dual Emission の Contentless FTS5、`sources.db` 分離、順位ベース RRF、固定予算 3 段階開示、`brain eval`
3. [03-metabolize.md](./03-metabolize.md) — Prepare/Propose/Stage/Apply の 4 段分離、Rust 側権限物理強制、増分シグナル表＋O(1) 固定予算、ストライク制＆ルール卒業、最小 Digest
4. [04-guard.md](./04-guard.md) — 純粋関数 `brain check --staged`（`HEAD` ポリシー読取＋Rust 内蔵シークレットスキャナ）、透過フックディスパッチャ、Standard/Strict 2 モード機密隔離、Nonce 両側照合 untrusted framing＋Taint 自動 Level C 昇格

## 実装フェーズ（依存順）
- **Phase 1 (MVP：新規作成と決定論的ガード)**：`init` / `doctor` / `hooks install` / `check --staged` / `check --range` / `capture` / `journal`（追加・`show`）/ `note`（新規作成専用）/ `lint` / `brief`（固定参照・上限厳守）
- **Phase 2 (Retrieval & 更新)**：`reindex` / `find` / `read`（`--json`＋ファイル全体 `rev`）/ `note` 更新（CAS 楽観ロック）/ `correct` / `supersede` / `retract` / `mv` / `eval`
- **Phase 3 (Metabolize & Release)**：`reflect --prepare / --stage / --apply`（最小 Digest＋Level C 物理強制）、クロスビルド CI リリース、個人 Vault dogfooding 移行
