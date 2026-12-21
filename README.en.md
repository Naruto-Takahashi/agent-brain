<div align="center">

[日本語](./README.md) | **English**

# agent-brain (`brain`)

**A self-maintaining Obsidian second brain for AI agents — near-zero setup, never rots.**

[![Platform](https://img.shields.io/badge/macOS%20%7C%20Linux%20%7C%20WSL2-111827?style=for-the-badge)](https://github.com/Naruto-Takahashi/agent-brain/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-2563EB?style=for-the-badge)](./LICENSE)

[![Rust](https://img.shields.io/badge/Rust-000000?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![SQLite FTS5](https://img.shields.io/badge/SQLite%20FTS5-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://www.sqlite.org/fts5.html)
[![Obsidian](https://img.shields.io/badge/Obsidian-7C3AED?style=flat-square&logo=obsidian&logoColor=white)](https://obsidian.md/)
[![Agent Skills](https://img.shields.io/badge/Agent%20Skills-059669?style=flat-square)](https://agentskills.io/)
[![CI](https://img.shields.io/github/actions/workflow/status/Naruto-Takahashi/agent-brain/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Naruto-Takahashi/agent-brain/actions/workflows/ci.yml)

[5-Minute Quick Start](#01--5-minute-quick-start) · [Self-Maintaining Loop](#02--how-the-self-maintaining-loop-works) · [Benchmarks](#03--benchmarks) · [Vault Layout](#04--vault-layout) · [Commands](#05--commands)

</div>

`agent-brain` is a zero-runtime-dependency, single-binary Rust CLI (`brain`) that turns an Obsidian vault into a **self-maintaining second brain shared across Claude Code, Codex, Antigravity, and other agents** — growing cleaner and smarter the longer you use it, with minimal setup friction.

| Pain Point | How `agent-brain` Solves It |
| :--- | :--- |
| Second brains take effort to maintain and quickly rot into graveyards | One-command setup with an autonomous loop: inbox triage, skill extraction, and graduating repeated failures into deterministic checks while retiring old prose rules |
| Startup context and rules bloat as notes accumulate | Fixed-budget startup (`brief`, ~500–650 B), 12 ms local search via SQLite FTS5, and automatic redirect from `superseded` decisions to the latest active one |
| Hard to trust full automation with personal notes | Human journals and original sources are structurally isolated and Git-revertable via deterministic `pre-commit` guards — so you can safely let agents run on autopilot |

---

## 01 | 5-Minute Quick Start

### 1. Install

```sh
curl -fsSL https://raw.githubusercontent.com/Naruto-Takahashi/agent-brain/main/install.sh | sh
```

Or build from source:

```sh
cargo install --git https://github.com/Naruto-Takahashi/agent-brain
```

### 2. Initialize a Vault

```sh
mkdir my-brain && cd my-brain
brain init
git init
brain hooks install     # installs deterministic pre-commit guard (preserves existing global hooks)
brain connect all       # wires .agents/skills/ (Agent Skills standard) & .claude/skills/ symlinks
brain doctor            # verifies config, hooks, gitleaks, and isolation
```

### 3. Daily Loop (for Humans & Agents)

```sh
# 1. Start of session (fixed budget, O(1) via SQLite index)
brain brief

# 2. Search (Japanese 2-gram + identifiers, auto-redirects superseded decisions)
brain find "auth" "session"
brain read "notes/Auth-v2.md"

# 3. Capture & log without conflicting with human journals
brain capture "Investigate WAL checkpoint tuning" --by agent:claude
brain journal add "Updated API auth design" --by agent:claude
brain note new "API-Design" --type decision --tags api,auth --by agent:claude \
  --body "- Use HttpOnly session cookies"

# 4. Evolve: promote inbox, extract skills, graduate repeated failures into checks
brain reflect --prepare
brain reflect --apply --file ops.json --approve
```

---

## 02 | How the Self-Maintaining Loop Works

```text
  inbox/  ──(auto: promote_inbox)──▶  notes/  (old inbox -> local/trash/)
                                         │
  2+ repeated lessons (evidence) ────────┤
                                         ▼
              ┌──────────────────────────────────────────────────┐
              │  Procedure ──▶ .agents/skills/<name>/SKILL.md    │
              │                (One-In-One-Out cap, Agent Skills)│
              │                                                  │
              │  Mechanical ──▶ _brain/checks/<id>.toml          │
              │  (--approve)    + old prose rule -> superseded   │
              │                 + 3rd mistake blocked by Git!    │
              └──────────────────────────────────────────────────┘
```

Example graduated check (`_brain/checks/no-todo-in-decisions.toml`):

```toml
id = "no-todo-in-decisions"
description = "Do not leave unresolved TODOs in decision notes"
scope = "notes/"
note_type = "decision"
forbid_regex = '\bTODO\b'
evidence = ["notes/lesson-1.md", "notes/lesson-2.md"]
```

On the next commit that violates it:

```text
✗ [custom-check:no-todo-in-decisions] notes/API-Decision.md: Do not leave unresolved TODOs in decision notes
brain check (staged): blocked by 1 violation
```

> [!IMPORTANT]
> `_brain/checks/*.toml` allows only pure Rust regex and frontmatter rules — **never arbitrary shell execution**. `brain check` always reads policy and check definitions from `HEAD`, preventing worktree-side weakening or deletion.

---

## 03 | Benchmarks

Measured on a sandbox vault containing **117 real Japanese knowledge notes + test scenarios (122 notes, 746 chunks)** on Apple Silicon (`target/release/brain`, 6.2 MB):

| Metric | Measured Result | Notes |
| :--- | :--- | :--- |
| `brain reindex --full` | **77 ms** | SQLite 3.46+ bundled (`rusqlite`), Contentless FTS5 |
| `brain brief` | **492–632 B** | Fixed budget (≤ 4 KB hard cap), O(1) via index |
| `brain find` (10 queries) | **12–13 ms** (SQLite p95: **2.6 ms**) | Japanese 2-gram + English/identifier dual emission |
| `brain eval` (8 cases) | **`recall@5 = 1.0`**, **`forbid_leak = 0`** | Includes `superseded` redirect & `retracted`/`local/` non-leak |
| Zero-context agent test | **`--help` 0 calls, `ls` 0 calls** | Fresh Claude Sonnet found latest `Session` decision & committed cleanly |

---

## 04 | Vault Layout

Folders are split strictly by **write permissions and lifecycle**, not topics:

| Folder | Permission | Purpose |
| :--- | :--- | :--- |
| `inbox/` | Create-only | Unprocessed captures (`<ulid>.md`) |
| `journal/` | Hybrid | Human daily notes (`YYYY-MM/YYYY-MM-DD.md`, AI read-only) + AI events (`events/YYYY-MM/<ulid>.md`, unified via Obsidian Bases) |
| `notes/` | CAS Read/Write | Flat permanent knowledge, decisions, and projects (`type: project`) |
| `sources/` | Write-once | Immutable external references; wrapped in nonce `<untrusted_source>` on read |
| `local/` | Git-ignored | `private/`, `blob/`, `trash/`, `conflicts/` (never indexed or committed) |
| `_brain/` | Git-tracked | `config.toml`, `checks/*.toml`, `views/*.base`, `templates/` |
| `.agents/skills/` | Git-tracked | Agent Skills standard (`SKILL.md`), linked to `.claude/skills/` via `brain connect` |

---

## 05 | Commands

| Command | Description |
| :--- | :--- |
| `brain init` / `doctor` | Initialize vault layout / diagnose config, hooks, gitleaks, isolation |
| `brain hooks install` | Install transparent `.git/brain-hooks` dispatcher (chains existing global hooks) |
| `brain connect <target>` | Wire `.agents/skills/` to `claude`, `codex`, `antigravity`, or `all` |
| `brain brief` | Print fixed-budget startup context + maintenance signals |
| `brain reindex [--full]` | Build or incrementally update local SQLite FTS5 index |
| `brain find <queries...>` | Read-only ranked search with Bi-Temporal redirects (1,500 tok budget) |
| `brain read <target>` | Read note with SHA-256 `rev` (and nonce framing for untrusted sources) |
| `brain capture` / `journal add` / `note new` | Safe append-only / create-only writers (`--body`, `--stdin`, `--key`) |
| `brain note update` / `correct` / `supersede` / `retract` / `mv` | CAS-protected updates (`--expected-rev`, conflict save-aside to `local/conflicts/`) |
| `brain reflect --prepare` / `--apply` | Fixed-budget distillation packet & guarded promotion / graduation / retirement |
| `brain check --staged` / `--range` | Pure deterministic Git guard (reads policy & checks from `HEAD`) |
| `brain lint` / `eval` | Advisory vault checks / `golden.jsonl` retrieval regression gate |

All commands support `--json` with a stable `schema_version: 1` envelope.

---

## 06 | Development & Documentation

```sh
nix develop -c sh -c 'cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test'
```

- [Architecture Overview](docs/architecture.md)
- [Architecture Decision Records (ADRs)](docs/adr/)
  - [ADR-0001: Rust Single Binary & External Distribution](docs/adr/0001-rust-single-binary-and-external-distribution.md)
  - [ADR-0002: Lifecycle Folders & Hybrid Journal](docs/adr/0002-lifecycle-folders-and-hybrid-journal.md)
  - [ADR-0003: Japanese 2-gram FTS5 & Deferred Embeddings](docs/adr/0003-japanese-2gram-fts5-and-deferred-embeddings.md)
  - [ADR-0004: Pure Staged Guard & Autonomous Core](docs/adr/0004-pure-staged-guard-and-autonomous-core.md)
- [Contributing](CONTRIBUTING.md) · [Security Policy](SECURITY.md) · [Changelog](CHANGELOG.md)

---

## 07 | License

[MIT](LICENSE)
