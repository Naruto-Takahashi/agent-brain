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

[In Action](#01--see-it-in-action) · [5-Minute Quick Start](#02--5-minute-quick-start) · [Other Tools](#03--how-this-differs-from-other-tools) · [Self-Maintaining Loop](#04--how-the-self-maintaining-loop-works) · [Benchmarks](#05--benchmarks) · [Commands](#07--commands)

</div>

`agent-brain` is a zero-runtime-dependency, single-binary Rust CLI (`brain`) that turns an Obsidian vault into a **self-maintaining second brain shared across Claude Code, Codex, Antigravity, and other agents** — growing cleaner and smarter the longer you use it, with minimal setup friction.

| Pain Point | How `agent-brain` Solves It |
| :--- | :--- |
| Second brains take effort to maintain and quickly rot into graveyards | One-command setup with an autonomous loop: inbox triage, skill extraction, and graduating repeated failures into deterministic checks while retiring old prose rules |
| Startup context and rules bloat as notes accumulate | Fixed output budget for startup (`brief`, ~500–650 B), lightweight index-backed retrieval, 12 ms local search via SQLite FTS5, and automatic redirect from `superseded` decisions to the latest active one |
| Hard to trust full automation with personal notes | The `brain` CLI writes to separate files from human journals and original sources, and changes are recoverable from Git history (committed work) and local trash (`90-local/trash/`). CI's `brain check --range` is the last line of defense — so you can let agents run routine maintenance with confidence |

---

## 01 | See It in Action

You don't need to memorize CLI flags. Just talk to Claude Code, Codex, or Antigravity as usual while `brain` maintains memory and rules behind the scenes:

```text
Day 1 (Claude Code)
  You:    "Let's switch auth from JWT to HttpOnly session cookies."
  Claude: runs `brain supersede` -> freezes "Auth-JWT", creates "Auth-Session"

Day 2 (Codex)
  You:    "Design the API endpoints using our JWT auth policy."
  Codex:  runs `brain find "JWT"` -> auto-redirected to "Auth-Session"
          "Auth was updated to session cookies yesterday — I'll design around that."

Day 5 (same mistake happens twice)
  brief:  "1 repeated signal (tag:decision-todo ×2) -> brain reflect --prepare"
  Agent:  uses bundled `brain-reflect` skill to propose `_brain/checks/no-todo-in-decisions.toml`
          -> once approved, retires the old prose rule as `superseded` -> 3rd violation is blocked by pre-commit
```

---

## 02 | 5-Minute Quick Start

> [!NOTE]
> CLI diagnostic messages and the initial `AGENTS.md` template are currently in Japanese (the core search engine handles English, identifiers, and CJK equally).

### A. Let Your AI Agent Set It Up (Recommended)

Paste one line into Claude Code, Codex, or Antigravity:

**Starting a fresh vault:**

```text
Follow the README at https://github.com/Naruto-Takahashi/agent-brain to install `brain` and initialize the current directory as a new vault (`brain init`, `git init`, `brain hooks install`, `brain connect all`, `brain doctor`).
```

**Migrating an existing Obsidian vault (non-destructive — existing files are never overwritten):**

```text
Follow the README at https://github.com/Naruto-Takahashi/agent-brain to install `brain` and adopt it non-destructively in this existing Obsidian vault. Keep my existing notes and AGENTS.md untouched, map `[folders]` in `_brain/config.toml` to my current folder layout if needed, and run `brain hooks install`, `brain connect all`, `brain reindex`, and `brain doctor`.
```

### B. Manual Install & First Demo (run top to bottom — nothing should fail)

```sh
sh -c "$(curl -fsSL https://raw.githubusercontent.com/Naruto-Takahashi/agent-brain/main/install.sh)"
```

Or build from source: `cargo install --git https://github.com/Naruto-Takahashi/agent-brain`

```sh
mkdir my-brain && cd my-brain
brain init              # creates vault layout + bundled `brain-reflect` skill (never overwrites existing files)
git init
brain hooks install     # installs deterministic pre-commit guard (preserves existing global hooks)
brain connect all       # wires .agents/skills/ (Agent Skills standard) & .claude/skills/ symlinks
brain doctor            # verifies config, hooks, gitleaks, and isolation

# 1) Record a first decision (writes auto-update the local index)
brain note new "Auth-JWT" --type decision --tags api,auth --by agent:claude \
  --body "Use JWT-based authentication"

# 2) The decision changed: the old note is frozen as superseded and a new note is created
REV=$(brain read "Auth-JWT" --json | jq -r .rev)
brain supersede "Auth-JWT" --expected-rev "$REV" --title "Auth-Session" \
  --by agent:claude "Switch to HttpOnly-cookie session authentication"

# 3) Search for the OLD keyword -> auto-redirects to the latest "Auth-Session" decision
brain find "JWT"
brain read "Auth-Session"
```

Success means `find "JWT"` returns the latest Session decision tagged `replaced_from: 30-notes/Auth-JWT.md` (without `jq`, copy the `rev` from `brain read ... --json` by hand).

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

## 03 | How This Differs from Other Tools

`agent-brain` avoids reinventing what existing tools already do well, and is designed to pair cleanly with them:

| Tool | Where it shines (why pick it) | Difference / how to combine with `agent-brain` |
| :--- | :--- | :--- |
| [**`obsidianmd/obsidian-skills`**](https://github.com/obsidianmd/obsidian-skills) + Obsidian official CLI (v1.12+)<br>![stars](https://img.shields.io/github/stars/obsidianmd/obsidian-skills?style=flat-square&label=stars) | Official Obsidian team package — the most reliable way to teach agents Markdown, Bases, Canvas, and live app automation | **Complementary, not competing**: use official skills for Obsidian formats/UI, and `brain` for headless search, decision lifecycles, distillation, and Git guards |
| [**`tobi/qmd`**](https://github.com/tobi/qmd)<br>![stars](https://img.shields.io/github/stars/tobi/qmd?style=flat-square&label=stars) | Three-stage hybrid search (BM25 + embeddings + local LLM reranking) that nails vague conversational queries | Pick (or pair with) `qmd` when semantic recall is top priority. `brain` focuses on zero-model 12 ms CJK/identifier search integrated with decision redirects and graduating checks |
| [**`thedotmack/claude-mem`**](https://github.com/thedotmack/claude-mem)<br>![stars](https://img.shields.io/github/stars/thedotmack/claude-mem?style=flat-square&label=stars) | Effortless cross-agent background capture, AI compression, and automatic context reinjection | Pick `claude-mem` for an automatic background session store. `brain` runs with no daemon and grows a Git-owned Markdown vault you directly read and edit in Obsidian |
| [**`breferrari/obsidian-mind`**](https://github.com/breferrari/obsidian-mind)<br>![stars](https://img.shields.io/github/stars/breferrari/obsidian-mind?style=flat-square&label=stars) | Polished conversation-driven vault workflow covering standups, meeting dumps, and end-of-day wrap-ups | Compared to a multi-runtime stack (Node 22 + `shardmind` + `qmd` + live Obsidian 1.12), `brain` ships as a **6.2 MB zero-runtime binary** with code-enforced CAS, superseded redirects, and check graduation |
| Claude Code Auto-Memory / `/dream` | Zero extra setup for automatic memory capture and tidying inside Claude Code | Great for single-agent short-term memory; use `brain` when you want a shared, Git-governed source of truth across Claude Code, Codex, and Antigravity |

---

## 04 | How the Self-Maintaining Loop Works

```text
  00-inbox/  ──(auto: promote_inbox)──▶  30-notes/  (old inbox -> 90-local/trash/)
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
scope = "30-notes/"
note_type = "decision"
forbid_regex = '\bTODO\b'
evidence = ["30-notes/lesson-1.md", "30-notes/lesson-2.md"]
```

On the next commit that violates it:

```text
✗ [custom-check:no-todo-in-decisions] 30-notes/API-Decision.md: Do not leave unresolved TODOs in decision notes
brain check (staged): blocked by 1 violation
```

> [!IMPORTANT]
> `_brain/checks/*.toml` allows only pure Rust regex and frontmatter rules — **never arbitrary shell execution**. `brain check` always reads policy and check definitions from `HEAD`, preventing worktree-side weakening or deletion.

---

## 05 | Benchmarks

Measured on a sandbox vault containing **117 real Japanese knowledge notes + test scenarios (122 notes, 746 chunks)** on Apple Silicon (`target/release/brain`, 6.2 MB):

| Metric | Measured Result | Notes |
| :--- | :--- | :--- |
| `brain reindex --full` | **77 ms** | SQLite 3.46+ bundled (`rusqlite`), Contentless FTS5 |
| `brain brief` | **492–632 B** | Fixed output budget (≤ 4 KB hard cap), lightweight index-backed retrieval |
| `brain find` (10 queries) | **12–13 ms** (SQLite p95: **2.6 ms**) | Japanese 2-gram + English/identifier dual emission |
| `brain eval` (8 cases) | **`recall@5 = 1.0`**, **`forbid_leak = 0`** | Includes `superseded` redirect & `retracted`/`90-local/` non-leak |
| Zero-context agent test | **`--help` 0 calls, `ls` 0 calls** | Fresh Claude Sonnet found latest `Session` decision & committed cleanly |

---

## 06 | Vault Layout

Folders are split strictly by **write permissions and lifecycle**, not topics:

| Folder | Permission | Purpose |
| :--- | :--- | :--- |
| `00-inbox/` | Create-only | Unprocessed captures (`<ulid>.md`) |
| `10-journal/` | Hybrid | Human daily notes (`YYYY-MM/YYYY-MM-DD.md`, AI read-only) + AI events (`events/YYYY-MM/<ulid>.md`, unified via Obsidian Bases) |
| `20-sources/` | Write-once | Immutable external references; wrapped in nonce `<untrusted_source>` on read |
| `30-notes/` | CAS Read/Write | Flat permanent knowledge, decisions, and projects (`type: project`) |
| `90-local/` | Git-ignored | `private/`, `blob/`, `trash/`, `conflicts/` (never indexed or committed) |
| `_brain/` | Git-tracked | `config.toml`, `checks/*.toml`, `views/*.base`, `templates/` |
| `.agents/skills/` | Git-tracked | Agent Skills standard (`SKILL.md`), linked to `.claude/skills/` via `brain connect` |

---

## 07 | Commands

| Command | Description |
| :--- | :--- |
| `brain init` / `doctor` | Initialize vault layout / diagnose config, hooks, gitleaks, isolation |
| `brain hooks install` | Install transparent `.git/brain-hooks` dispatcher (chains existing global hooks) |
| `brain connect <target>` | Wire `.agents/skills/` to `claude`, `codex`, `antigravity`, or `all` |
| `brain brief` | Print fixed-budget startup context + maintenance signals |
| `brain reindex [--full]` | Build or incrementally update local SQLite FTS5 index |
| `brain find <queries...>` | Ranked search with Bi-Temporal redirects (1,500 tok budget; notes edited outside the CLI are indexed automatically before searching) |
| `brain read <target>` | Read note with SHA-256 `rev` (and nonce framing for untrusted sources) |
| `brain capture` / `journal add` / `note new` | Safe append-only / create-only writers (`capture`/`journal add`: text arg or `-` for stdin; `note new`: `--body`, `-` for stdin, starting with `---` to supply frontmatter, and `--dir <subfolder>`; `--key` idempotency only on `capture`/`journal add`) |
| `brain note edit <target> --expected-rev <rev> --old <old> --new <new>` | Replace exactly one occurrence, frontmatter included (zero or multiple matches: exit 2, nothing changed) |
| `brain note update` / `correct` / `supersede` / `retract` / `mv` | CAS-protected updates (all but `note update` are top-level; `--expected-rev` required, conflicts saved aside to `90-local/conflicts/`) |
| `brain reflect --prepare` / `--apply` / `--approve-pending` | Fixed-budget distillation packet, guarded promotion / graduation / retirement, and resuming pending approvals |
| `brain check --staged` / `--range` | Pure deterministic Git guard (reads policy & checks from `HEAD`) |
| `brain sync [--no-push] [--message <MSG>]` | One-shot Git sync (fetch → pre-integration checks → `rebase --autostash` → `check --staged` → commit → check every outgoing commit → push with an explicit refspec; no daemon). Stops without changes on in-progress operations, detached HEAD or pre-staged changes. Rebase conflicts are rolled back; if re-applying uncommitted changes conflicts, it resets to the pre-sync HEAD and re-applies them (when that fails, it prints the HEAD and stash OIDs needed to recover) |
| `brain lint` / `eval` | Advisory vault checks / `golden.jsonl` retrieval regression gate |

All commands support `--json` with a stable `schema_version: 1` envelope.

---

## 08 | Development & Documentation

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

## 09 | License

[MIT](LICENSE)
