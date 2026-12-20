# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Phase 1 (MVP) Rust CLI (`brain`): `init`, `doctor`, `hooks install`, `check --staged`, `check --range`, `capture`, `journal add`, `journal show`, `note new`, `lint`, `brief`.
- Pure-function staged/range guard (`check`) with `HEAD`-sourced policy/gitleaks config, built-in secret scanner, forbidden path protection, immutable source protection, duplicate ULID check, and `AGENTS.md` byte budget enforcement.
- Transparent Git hook dispatcher (`.git/brain-hooks/`) preserving existing global `core.hooksPath` and embedding absolute binary paths for GUI clients.
- Architecture and domain design specifications (`docs/`).
- Phase 2 (Retrieval & updates): `reindex [--full]`, `find`, `read`, `note update`, `correct`, `supersede`, `retract`, `mv`, `eval`.
- Contentless FTS5 index (`index.db` / separate `sources.db`) under `$XDG_CACHE_HOME/agent-brain/<vault-hash>/` (fallback `.brain/`), with NFKC + camelCase normalization, Japanese bigram + terminal-unigram indexing, identifier dual emission, `pulldown-cmark` H1–H3 chunking, `flock` single writer, `mtime+size` fast path, and verified atomic full rebuild.
- Read-only search with quoted/bound queries, L0→L3 zero-hit relaxation, rank-based RRF across queries × channels, note aggregation, 1-hop `related`, Bi-Temporal `superseded` redirection, on-disk verification before output, and a 1,500-token budget.
- `read` with whole-file SHA-256 `rev` and nonce-on-both-ends `<untrusted_source>` framing for `sources/` and `inbox/`; CAS updates with `local/conflicts/` save-aside (exit code 3); `eval` reporting `recall@5`, `forbid-leak`, and `p95`.
