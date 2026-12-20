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

## Design Specifications

- [Architecture Overview](docs/architecture.md)
- [01. Data Model & Capture/Write](docs/01-data-model.md)
- [02. Retrieve & Context Delivery](docs/02-retrieval.md)
- [03. Distill & Metabolize](docs/03-metabolize.md)
- [04. Govern & Guard](docs/04-guard.md)

## License

[MIT](LICENSE)
