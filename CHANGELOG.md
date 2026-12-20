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
