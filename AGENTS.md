# AGENTS.md (`agent-brain`)

このリポジトリは、配布可能な Obsidian 外部脳エンジン `agent-brain`（Rust 単一バイナリ CLI: `brain`）の正本である。

## 設計仕様（正本）
- 現在のアーキテクチャ（Living Doc）: `docs/architecture.md`
- 意思決定記録（不変 ADR）: `docs/adr/`（`0001`〜`0004`）

## 開発コマンド（Nix Flakes 環境）
- フォーマット確認: `nix develop -c cargo fmt --all -- --check`
- Lint: `nix develop -c cargo clippy --all-targets -- -D warnings`
- テスト実行: `nix develop -c cargo test`

## 厳守事項
- 検査コマンドは出力の抜粋ではなく、必ず終了コード（exit code）で成否を判断する。
- コミットメッセージは `type(scope): 説明` 形式（絵文字は hook が自動付与）。
- `flake.nix` や新規ファイル追加後は `git add` してから `nix develop` を実行する。
