# agent-brain (`brain`)

A zero-runtime-dependency Rust CLI engine for building a durable, multi-agent Obsidian second brain (Claude Code / Codex / Antigravity / Obsidian).

## Design Specifications
- [Architecture Overview](docs/architecture.md)
- [01. Data Model & Capture/Write](docs/01-data-model.md)
- [02. Retrieve & Context Delivery](docs/02-retrieval.md)
- [03. Distill & Metabolize](docs/03-metabolize.md)
- [04. Govern & Guard](docs/04-guard.md)

## Development
```sh
nix develop -c cargo test
```
