# agent-brain (`brain`)

**An autonomous, self-maintaining Obsidian second brain for multi-agent workflows — with near-zero setup friction.**

> Keep human journals and original sources structurally untouchable, let AI agents organize, distill, and recall in the background, and rely on Git + deterministic guards instead of "please don't break my vault" prompts.

## Why `agent-brain`?

- **Zero-runtime single Rust binary** (`rusqlite` bundled SQLite + FTS5) — works consistently across macOS, Linux, and WSL2 with Claude Code, Codex, Antigravity, and Obsidian.
- **Human-safe by structure**: Human journals (`journal/YYYY-MM/YYYY-MM-DD.md`) and original references (`sources/`) are protected from agent overwrites; agents write append-only ULID entries (`inbox/`, `journal/events/`) integrated in Obsidian via Bases.
- **Deterministic guards**: `brain check --staged` runs as a pure function over staged Git blobs and `HEAD` policy — blocking secret leaks, forbidden paths, source tampering, and duplicate ULIDs without ever stalling commits on calendar-based staleness.

## Quick Start (Development)

```sh
nix develop -c cargo test
nix develop -c cargo run -- --help
```

## Documentation

- [Architecture Overview](docs/architecture.md) (Living Doc)
- [Architecture Decision Records (ADRs)](docs/adr/)
  - [ADR-0001: Rust Single Binary & External Distribution](docs/adr/0001-rust-single-binary-and-external-distribution.md)
  - [ADR-0002: Lifecycle Folders & Hybrid Journal](docs/adr/0002-lifecycle-folders-and-hybrid-journal.md)
  - [ADR-0003: Japanese 2-gram FTS5 & Deferred Embeddings](docs/adr/0003-japanese-2gram-fts5-and-deferred-embeddings.md)
  - [ADR-0004: Pure Staged Guard & Autonomous Core](docs/adr/0004-pure-staged-guard-and-autonomous-core.md)

## License

[MIT](LICENSE)
