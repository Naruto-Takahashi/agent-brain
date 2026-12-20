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

### Security
- `check`: gitleaks now runs from an isolated source (no worktree `.gitleaksignore`, inline `gitleaks:allow` disabled, external `extend` rejected); config deletion and protection-weakening changes require `AGENT_BRAIN_APPROVE_POLICY_CHANGE=1`; `--range` applies the range-start policy to every commit; forbidden paths are case-insensitive; symlinks/gitlinks, case-colliding and non-UTF-8 paths are rejected; deleting or renaming `journal/events/` files is a violation; unreadable `HEAD` is no longer treated as a first commit.
- File operations refuse to follow symlinks; Markdown and idempotency records are published atomically with a pending state; hooks reinstall is atomic with a re-entry guard; built-in scanner covers binary/UTF-16 content; `brief --json` rejects budgets smaller than the envelope.
