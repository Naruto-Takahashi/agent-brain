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

[5-Minute Quick Start](#01--5-minute-quick-start) · [Other Tools](#02--how-this-differs-from-other-tools) · [Self-Maintaining Loop](#03--how-the-self-maintaining-loop-works) · [Benchmarks](#04--benchmarks) · [Vault Layout](#05--vault-layout) · [Commands](#06--commands)

</div>

`agent-brain` is a zero-runtime-dependency, single-binary Rust CLI (`brain`) that turns an Obsidian vault into a **self-maintaining second brain shared across Claude Code, Codex, Antigravity, and other agents** — growing cleaner and smarter the longer you use it, with minimal setup friction.

| Pain Point | How `agent-brain` Solves It |
| :--- | :--- |
| Second brains take effort to maintain and quickly rot into graveyards | One-command setup with an autonomous loop: inbox triage, skill extraction, and graduating repeated failures into deterministic checks while retiring old prose rules |
| Startup context and rules bloat as notes accumulate | Fixed output budget for startup (`brief`, ~500–650 B), lightweight index-backed retrieval, 12 ms local search via SQLite FTS5, and automatic redirect from `superseded` decisions to the latest active one |
| Hard to trust full automation with personal notes | The `brain` CLI writes to separate files from human journals and original sources, and changes are recoverable from Git history (committed work) and local trash (`local/trash/`). CI's `brain check --range` is the last line of defense — so you can let agents run routine maintenance with confidence |

---

## 01 | 5-Minute Quick Start

### 1. Install

```sh
sh -c "$(curl -fsSL https://raw.githubusercontent.com/Naruto-Takahashi/agent-brain/main/install.sh)"
```

Or build from source:

```sh
cargo install --git https://github.com/Naruto-Takahashi/agent-brain
```

### 2. First demo from an empty vault (run top to bottom — nothing should fail)

```sh
mkdir my-brain && cd my-brain
brain init
git init
brain hooks install     # installs deterministic pre-commit guard (preserves existing global hooks)
brain connect all       # wires .agents/skills/ (Agent Skills standard) & .claude/skills/ symlinks
brain doctor            # verifies config, hooks, gitleaks, and isolation

# 1) Record a first decision (body via --body; `-` reads stdin)
brain note new "Auth-JWT" --type decision --tags api,auth --by agent:claude \
  --body "Use JWT-based authentication"

# 2) The decision changed: the old note is frozen as superseded and a new note is created
REV=$(brain read "Auth-JWT" --json | jq -r .rev)   # revision for optimistic locking
brain supersede "Auth-JWT" --expected-rev "$REV" --title "Auth-Session" \
  --by agent:claude "Switch to HttpOnly-cookie session authentication"

# 3) Refresh the index and search for the OLD keyword
brain reindex
brain find "JWT"        # <- auto-redirects to the latest "Auth-Session" decision
brain read "Auth-Session"
```

Success means `find "JWT"` returns the latest Session decision tagged `replaced_from: notes/Auth-JWT.md` (without `jq`, copy the `rev` from `brain read ... --json` by hand).

### 3. Daily Loop (for Humans & Agents)

```sh
# 1. Start of session (fixed output budget, lightweight index-backed retrieval)
brain brief

# 2. Search (Japanese 2-gram + identifiers, auto-redirects superseded decisions)
brain find "auth" "session"
brain read "Auth-Session"

# 3. Capture & log without conflicting with human journals
brain capture "Investigate WAL checkpoint tuning" --by agent:claude   # text optional, or `-` for stdin
brain journal add "Updated API auth design" --by agent:claude         # --key = idempotency (capture / journal add only)
brain note new "API-Design" --type decision --tags api,auth --by agent:claude \
  --body "Use HttpOnly session cookies"

# 4. Mutations are top-level commands (--expected-rev required; get REV from `brain read --json` right before)
brain correct "API-Design" --expected-rev "$REV" "Corrected body"
brain retract "API-Design" --expected-rev "$REV" --reason "direction changed"
brain mv "API-Design" "API-Design-v2" --expected-rev "$REV"

# 5. Evolve: promote inbox, extract skills, graduate repeated failures into checks
brain reflect --prepare
brain reflect --apply --file ops.json --approve    # approve Level C ops (graduate_check) while applying
brain reflect --approve-pending                    # resume ops that were left pending approval
```

> [!TIP]
> **Tag repeated lessons with `--tags mistake,<topic>`** (e.g. `--tags mistake,sqlite`) when creating notes. Once a tag has two or more supporting notes, `reflect --prepare` surfaces it as a candidate for skill extraction or graduation into a check.

---

## 02 | How This Differs from Other Tools

| Tool | Strength | Difference / how to combine with `agent-brain` |
| :--- | :--- | :--- |
| Obsidian official CLI (v1.12+) | Drives the running Obsidian app (open notes, properties, plugins) | `brain` is Obsidian-independent: it works on files and Git directly, owning search, state transitions, and guards. Both share the same vault |
| [`tobi/qmd`](https://github.com/tobi/qmd) | Local search over Markdown (BM25 + vectors) | `brain` adds auto-redirect from superseded decisions to the latest, write-permission separation, and `pre-commit` guards. You may delegate search alone to qmd |
| Claude Code Auto-Memory / `/dream` | Automatic memory capture and tidying inside a single agent (Claude Code) | `brain` is a Git-tracked Markdown source of truth shared across Claude Code, Codex, and Antigravity. Keep tool memory as short-term notes; put decisions and lessons in `brain` |

---

## 03 | How the Self-Maintaining Loop Works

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

## 04 | Benchmarks

Measured on a sandbox vault containing **117 real Japanese knowledge notes + test scenarios (122 notes, 746 chunks)** on Apple Silicon (`target/release/brain`, 6.2 MB):

| Metric | Measured Result | Notes |
| :--- | :--- | :--- |
| `brain reindex --full` | **77 ms** | SQLite 3.46+ bundled (`rusqlite`), Contentless FTS5 |
| `brain brief` | **492–632 B** | Fixed output budget (≤ 4 KB hard cap), lightweight index-backed retrieval |
| `brain find` (10 queries) | **12–13 ms** (SQLite p95: **2.6 ms**) | Japanese 2-gram + English/identifier dual emission |
| `brain eval` (8 cases) | **`recall@5 = 1.0`**, **`forbid_leak = 0`** | Includes `superseded` redirect & `retracted`/`local/` non-leak |
| Zero-context agent test | **`--help` 0 calls, `ls` 0 calls** | Fresh Claude Sonnet found latest `Session` decision & committed cleanly |

---

## 05 | Vault Layout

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

## 06 | Commands

| Command | Description |
| :--- | :--- |
| `brain init` / `doctor` | Initialize vault layout / diagnose config, hooks, gitleaks, isolation |
| `brain hooks install` | Install transparent `.git/brain-hooks` dispatcher (chains existing global hooks) |
| `brain connect <target>` | Wire `.agents/skills/` to `claude`, `codex`, `antigravity`, or `all` |
| `brain brief` | Print fixed-budget startup context + maintenance signals |
| `brain reindex [--full]` | Build or incrementally update local SQLite FTS5 index |
| `brain find <queries...>` | Read-only ranked search with Bi-Temporal redirects (1,500 tok budget) |
| `brain read <target>` | Read note with SHA-256 `rev` (and nonce framing for untrusted sources) |
| `brain capture` / `journal add` / `note new` | Safe append-only / create-only writers (`capture`/`journal add`: text arg or `-` for stdin; `note new`: `--body`, `-` for stdin; `--key` idempotency only on `capture`/`journal add`) |
| `brain note update` / `correct` / `supersede` / `retract` / `mv` | CAS-protected updates (all but `note update` are top-level; `--expected-rev` required, conflicts saved aside to `local/conflicts/`) |
| `brain reflect --prepare` / `--apply` / `--approve-pending` | Fixed-budget distillation packet, guarded promotion / graduation / retirement, and resuming pending approvals |
| `brain check --staged` / `--range` | Pure deterministic Git guard (reads policy & checks from `HEAD`) |
| `brain lint` / `eval` | Advisory vault checks / `golden.jsonl` retrieval regression gate |

All commands support `--json` with a stable `schema_version: 1` envelope.

---

## 07 | Development & Documentation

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

## 08 | License

[MIT](LICENSE)
