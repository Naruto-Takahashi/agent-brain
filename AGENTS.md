# AGENTS.md (`agent-brain`)

このリポジトリは、配布可能な Obsidian 外部脳エンジン `agent-brain`（Rust 単一バイナリ CLI: `brain`）の正本である。

## 設計仕様（正本）
作業前に該当ドメインの確定設計書を読むこと。
- 全体概要・配布: `docs/architecture.md`
- データモデル・書込: `docs/01-data-model.md`
- 検索・配信: `docs/02-retrieval.md`
- 蒸留・代謝: `docs/03-metabolize.md`
- 安全境界・ガード: `docs/04-guard.md`

## 開発コマンド（Nix Flakes 環境）
- ビルド確認: `nix develop -c cargo check`
- テスト実行: `nix develop -c cargo test`
- フォーマット・Lint: `nix develop -c cargo clippy --all-targets -- -D warnings`

## 厳守事項
- 検査コマンドは出力の抜粋ではなく、必ず終了コード（exit code）で成否を判断する。
- コミットメッセージは `type(scope): 説明` 形式（絵文字は hook が自動付与）。
- `flake.nix` や新規ファイル追加後は `git add` してから `nix develop` を実行する。
