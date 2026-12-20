# Contributing to `agent-brain`

Thank you for your interest in contributing to `agent-brain`!
Our guiding principle is keeping a **small, clean, durable core** — prefer fixing root causes and keeping interfaces minimal over adding niche flags.

## Development Environment

We provide a reproducible Nix Flakes dev shell (Rust, `clippy`, `rustfmt`, `gitleaks`):

```sh
nix develop -c cargo test
nix develop -c cargo clippy --all-targets -- -D warnings
nix develop -c cargo fmt --check
```

Without Nix, any recent Rust toolchain (edition 2024) works:

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

## Pull Request Guidelines

1. Read the relevant design spec in `docs/` before making structural changes.
2. Add unit or integration tests (`tests/cli.rs`) for every behavior change or bug fix.
3. Ensure `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `cargo fmt --check` all exit with code `0`.
4. Use Conventional Commits (`feat(core): ...`, `fix(check): ...`, `docs(readme): ...`).
