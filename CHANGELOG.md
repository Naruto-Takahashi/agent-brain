# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Phase 1 (MVP) Rust CLI (`brain`): `init`, `doctor`, `hooks install`, `check --staged`, `check --range`, `capture`, `journal add`, `journal show`, `note new`, `lint`, `brief`.
- Pure-function staged/range guard (`check`) with `HEAD`-sourced policy/gitleaks config, built-in secret scanner, forbidden path protection, immutable source protection, duplicate ULID check, and `AGENTS.md` byte budget enforcement.
- Transparent Git hook dispatcher (`.git/brain-hooks/`) preserving existing global `core.hooksPath` and embedding absolute binary paths for GUI clients.
- Architecture Living Doc (`docs/architecture.md`) and ADRs (`docs/adr/0001`–`0004`).
- Phase 2 (Retrieval & updates): `reindex [--full]`, `find`, `read`, `note update`, `correct`, `supersede`, `retract`, `mv`, `eval`.
- Contentless FTS5 index (`index.db` / separate `sources.db`) under `$XDG_CACHE_HOME/agent-brain/<vault-hash>/` (fallback `.brain/`), with NFKC + camelCase normalization, Japanese bigram + terminal-unigram indexing, identifier dual emission, `pulldown-cmark` H1–H3 chunking, `flock` single writer, `mtime+size` fast path, and verified atomic full rebuild.
- Read-only search with quoted/bound queries, L0→L3 zero-hit relaxation, rank-based RRF across queries × channels, note aggregation, 1-hop `related`, Bi-Temporal `superseded` redirection, on-disk verification before output, and a 1,500-token budget.
- `read` with whole-file SHA-256 `rev` and nonce-on-both-ends `<untrusted_source>` framing for `sources/` and `inbox/`; CAS updates with `local/conflicts/` save-aside (exit code 3); `eval` reporting `recall@5`, `forbid-leak`, and `p95`.

### Changed
- `brain mv` requires `--expected-rev` (CAS; mismatches are saved to `local/conflicts/` with exit code 3).

### Fixed
- Index, search, read, and updates share one on-disk verification (`read_verified`): no symlink traversal, role re-checked on the real path, size/rev taken from the opened file.
- Search verifies every candidate, redirect hop, and related note against the file's current rev before use; stale index entries are dropped instead of leaking old snippets or paths.
- `supersede` / `mv` are applied through a persisted operation journal (`.brain/ops/`) and recovered by the next writer or `reindex`; `find` hides notes involved in pending operations.
- `find` enforces the 1,500-token budget on the final serialized output, including echoed queries, ambiguities, and warnings.
- CJK runs exclude punctuation inside kana blocks (e.g. `・`), matching FTS5 `unicode61` token boundaries.
- `supersede` rejects an `--effective` not after the old version's `effective`; redirects only resolve to `active` (or as-of-valid `superseded`) successors.
- `eval` checks every exposed reference by path, title, and ID.
- `reindex` reports scan/read failures (exit code 4) instead of keeping stale rows; `--full` aborts and keeps the existing DB when any file cannot be read.

### Security
- `check`: gitleaks runs from an isolated source (no worktree `.gitleaksignore`, inline `gitleaks:allow` disabled, external `extend` rejected); config deletion and protection-weakening changes require `AGENT_BRAIN_APPROVE_POLICY_CHANGE=1`; `--range` applies the range-start policy to every commit; forbidden paths are case-insensitive; symlinks/gitlinks, case-colliding and non-UTF-8 paths are rejected; deleting or renaming `journal/events/` files is a violation; unreadable `HEAD` is no longer treated as a first commit.
- File operations refuse to follow symlinks; Markdown and idempotency records are published atomically with a pending state; hooks reinstall is atomic with a re-entry guard; built-in scanner covers binary/UTF-16 content; `brief --json` rejects budgets smaller than the envelope.
