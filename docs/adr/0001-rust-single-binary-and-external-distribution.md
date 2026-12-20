# ADR-0001: Rust 単一バイナリと外部配布モデル

- **Status**: Accepted
- **Date**: 2026-12-21

## Context
複数ベンダーの AI エージェント（Claude Code / Codex / Antigravity）と人間（Obsidian）が共有する外部脳 CLI を、macOS / Linux / WSL2 向けに OSS 配布したい。候補として「Python 3.9+ 標準ライブラリを Vault 内へ同梱（Gradle Wrapper 型）」と「Rust 単一バイナリを外部配布（`cargo-dist` / GitHub Releases）」を比較検討した。

## Decision
**Rust 単一バイナリ（`rusqlite` の `bundled` feature で SQLite 3.43+ / FTS5 を静的リンク内包）を採用し、公開リポジトリをエンジン正本とする外部配布モデル**とする。

- ユーザー Vault（private リポジトリ）には実行コードを含めず、Markdown と `_brain/config.toml` のみを持つ。
- GUI クライアント（Obsidian Git 等）からの PATH 欠落に対しては、`brain hooks install` 時にバイナリの絶対パスをフックへ焼き込む。
- 複数マシン間のバージョンズレは `.brain/engine.lock` で照合する。
- 配布自動化は `cargo-dist` を第一候補とし、開発停滞リスクに備えて素の GitHub Actions マトリクスビルド（`macos-15` / `macos-15-intel` / `ubuntu-24.04` / `ubuntu-24.04-arm`）へ退避可能な構造を維持する。

## Consequences
- **Positive**: Python 標準ライブラリに YAML パーサが無い問題（Obsidian の実 frontmatter パース）と OS 間の SQLite 版差・FTS5 有無ガチャを 100% 根絶できる。起動 ~3ms で `pre-commit` やエージェント頻回呼び出しの摩擦が消え、Vault の Git 履歴にエンジンコードが混ざらない。
- **Negative**: 利用者がコア本体をその場で書き換えるには Rust 環境とリビルドが必要になる。この点は「本体は固定コアとし、拡張は `_brain/config.toml`・スキル・外部チェックに閉じる」ことで上流アップデートの安全性を優先する。
