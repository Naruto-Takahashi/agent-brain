# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.5] - 2027-01-01

### Added
- `brain note edit <target> --expected-rev <rev> --old <OLD> --new <NEW>`: CAS-protected replacement of exactly one occurrence anywhere in the file, frontmatter included. Zero or multiple matches, broken or lost frontmatter, and `id` changes are refused with exit 2 and no write.
- `brain note new --dir <DIR>` creates the note in a subfolder of the notes folder.
- `brain note new --body` accepts text starting with `---` as a note with its own frontmatter: keys and order are kept, `id`, `created` and `by` are added, and `type`, `tags` and `status` are filled only when missing. A `--type` or `--tags` flag that duplicates a key, and a supplied `id`, are errors.
- The generated `AGENTS.md` mentions `note edit`, `note new --dir` and `brain sync`.

### Changed
- `brain find` now updates a stale index before searching, so notes added or edited outside the CLI are found without `brain reindex`. It writes only when something changed, never modifies Markdown, and does not recover interrupted operations. If the update is not possible (lock contention, read-only cache), it searches the old index and warns that it is stale.
- When no note matches every term (relaxation L2/L3), `brain find` says so, returns at most 3 candidates and omits `related`.
- `note update` and `correct` keep a date-only `updated` value date-only.

### Fixed
- A newly created file that was not yet indexed was missing from `brain find` without any warning.

## [0.1.4] - 2026-12-29

### Changed
- `brain brief` and the generated `AGENTS.md` now say when to record a `mistake` note (on user correction or a noticed failure), what qualifies, and that a recurrence needs a new note because signals are counted per file. `brain journal add` is now recommended only for events not recorded elsewhere.

## [0.1.3] - 2026-12-21

### Changed
- Updated the bundled `.agents/skills/brain-reflect/SKILL.md` template with 5 curation criteria for existing notes (splitting, deduplication, retirement/freshness, skill promotion/retirement, and belief extraction), including guardrails against knowledge laundering, compaction cliff (preserving decision rationale and rejected alternatives), naive LRU retirement, and fear-only mistake logs.

## [0.1.2] - 2026-12-21

### Added
- `brain sync [--no-push] [--message <MSG>]`: one-shot, fail-closed Git sync (no daemon). Invariant: the only OID ever pushed is one whose whole outgoing range (including older unpushed commits, and the full history for an empty destination) just passed `check` (`--range` semantics with the destination's policy as floor), sent as `<oid>:refs/heads/<dest>` to an explicit remote with `--no-follow-tags`, so `remote.pushDefault`, `push.default=matching` and hooks that stage files after the check cannot widen what is sent (violations: exit 1, nothing pushed, local commits kept).
  - Requires the vault root to be the Git toplevel (exit 2). Takes a per-vault lock (`.brain/sync.lock`): only lock contention is retried (up to 5 s, then exit 3); I/O errors are exit 4. The lock only serializes `brain sync` runs, not other Git clients.
  - Refuses to touch anything (exit 3) during an in-progress rebase/merge/cherry-pick/revert/sequencer, on a detached HEAD, with unresolved conflicts, or when changes are already staged (so partial staging is never clobbered). Git query failures are errors, never "no changes".
  - Destination: `branch.<b>.remote`/`branch.<b>.merge`, else `origin` + the same branch name; no remote means local-only (`local_only: true`, stated in the human output). After `git fetch --prune`, a destination that differs from `<remote>/HEAD` is exit 3; a vanished upstream is exit 3; when neither the remote default branch nor an upstream is known (e.g. `origin` just added, empty remote) it stops with exit 2 and suggests `git remote set-head <remote> --auto` or a one-time `git push -u`. An explicitly configured upstream may publish to an empty remote.
  - Fetch failures keep Git's stderr and a coarse kind (`network` / `auth` / `config` / `other`, `offline` is true only for `network`); the local commit still happens and the run ends with exit 4. `--no-push` still fetches and integrates; it only suppresses the push.
  - Before integrating the fetched OID it rejects incoming paths in forbidden areas (exit 1, `blocked_incoming`) and incoming paths that would overwrite untracked or ignored local files (exit 3). Integration is `git rebase --autostash <fetched-oid>`; a rebase conflict is aborted (exit 3); if re-applying the autostash conflicts, it resets to the pre-sync HEAD and re-applies the stash (exit 3, nothing lost) or, if that fails, reports the pre/post HEAD and stash OIDs for recovery.
  - Changes are staged with `git add -A` (never `.brain/`), checked in-process with `check --staged` (violations unstage and exit 1; unstage failures are reported) and committed normally (hooks run; default message `auto: vault sync YYYY-MM-DD HH:MM:SS`). Nothing to do is `noop` (exit 0). On every exit path, an existing SQLite index is refreshed incrementally. `--json` (`schema_version: 1`, `result`: `noop` | `pulled` | `committed` | `pushed` | `blocked` | `blocked_outgoing` | `blocked_incoming`).

### Fixed
- `check` no longer reports `broken-frontmatter` / `duplicate-id` for templates under `_brain/templates/` (secret scanning, forbidden paths, special files and other checks still apply).
- `lint` no longer reports templates under `_brain/templates/` (Templater `{{...}}`, Zotero Integration Nunjucks `{% ... %}`) as broken frontmatter, oversize, or broken links; they still count as link targets.
- `brief` and `reflect --prepare` no longer count `README.md` (case-insensitive) in the inbox folder as an unprocessed entry.

## [0.1.1] - 2026-12-21

### Added
- `folders.notes` accepts either a string (`"30-notes"`) or an array (`["30-knowledge", "40-projects"]`) for zero-move migration of existing Obsidian vaults. Every entry and its subfolders (recursive) are the `notes` role for `brief`, `reflect`, indexing, `lint`, and title resolution. Each entry is validated like other folders and may not equal or contain/be contained by another folder (including other notes entries).
- `[journal] daily_path` (default `"{YYYY}-{MM}/{YYYY}-{MM}-{DD}.md"`, relative to `folders.journal`) controls where `journal show` reads the human journal, e.g. `"{YYYY}/{MM}/{YYYY}-{MM}-{DD}.md"`. Only `{YYYY}`, `{MM}`, `{DD}` are allowed (all three required); empty, absolute, `..`, dot-prefixed, non-`.md`, and `events/` paths are rejected.
- `journal add` records a `summary` frontmatter key (first non-empty line, whitespace collapsed, up to 80 characters).
- `init` bundles `_brain/views/projects.base` (`type == "project"`; views "進行中の案件" and "全案件"); `daily-events.base` shows `summary`.

### Changed
- **Default folder names are now numbered in steps of 10** so Obsidian's sidebar lists them in information-flow order: `00-inbox/`, `10-journal/` (events in `10-journal/events/`), `20-sources/`, `30-notes/`, `90-local/`. This applies to `Config::default()` and `brain init`. Existing vaults that set the unnumbered names (`inbox`, `journal`, `sources`, `notes`, `local`) explicitly in `[folders]` keep working unchanged; `local/` stays in the reserved forbidden paths alongside `90-local/`. Note that a vault without `_brain/config.toml` now resolves to the numbered names — add an explicit `[folders]` section to keep unnumbered folders.
- Bundled templates (`AGENTS.md`, `brain-reflect` skill, `.gitignore`), the `brief` recall protocol and maintenance line, the `reflect --prepare` ops example, `check` violation messages, and CLI help now use the resolved `[folders]` names (or the new defaults) instead of hard-coded `inbox/`, `notes/`, etc.
- Title resolution checks each notes folder's direct children first, then searches the notes folders recursively; multiple matches fail with an ambiguity error listing the candidate paths.
- `note new` / `promote_inbox` create notes in the first `folders.notes` entry; `supersede` creates the successor next to the old note (same folder as `mv`).
- `init` reads an existing `_brain/config.toml` first and creates only the resolved folders (no empty `30-notes/` next to `30-knowledge/`), puts `.gitkeep` only into folders it created, writes `.gitignore` with the resolved `local/`, and points out when an existing `.gitignore` does not exclude it.
- Declarative checks (`_brain/checks/<id>.toml`) without `scope` now cover every `folders.notes` entry of the trusted policy (`HEAD` plus range-start; the candidate config only on the first commit) instead of a fixed `notes/` prefix. `scope` is no longer serialized when omitted, and `graduate_check` leaves it unset by default. Explicit `scope` values behave as before.
- `check` treats removing a `folders.notes` entry that still has committed files as a policy weakening (requires approval); adding or reordering entries, or dropping an empty one (e.g. the built-in `30-notes` on the first commit), is not.

### Fixed
- `journal show` refuses a `daily_path` whose expansion leaves the human-journal role (e.g. into the isolation area or `events/`); the `events/` reservation is now case/Unicode-insensitive.
- Declarative checks without `scope` also cover notes folders added by a valid candidate config (union with the trusted policy; removing populated entries still needs approval).
- `supersede` records `supersedes` / `superseded_by` as vault-relative path links with the title as display text (`[[30-notes/案件/決定B|決定B]]`), so same-named notes in other roots/subfolders are never confused. `retract --restore-previous` and search redirects match the resolved path; legacy title-only links are followed only when they resolve uniquely (path links fall back to the title after `mv`).
- Title resolution no longer prefers direct children: every match under all notes folders is collected with one normalization (NFC + lowercase), and multiple matches require a path.
- `init` writes `.gitignore` entries for the configured isolation folder and both reserved ones (`90-local/`, `local/`), and checks an existing `.gitignore` by its effective result (`git check-ignore` in a Git repo, last-match-wins with negations otherwise) for the configured folder and any reserved one present on disk.
- The daily template carries a `date: {{date}}` property and `daily-events.base` filters with `if(this.date, date == date(this.date), date == date(this.file.basename))`, so custom `daily_path` file names work.
- Folder names reject dot-prefixed path segments anywhere (they would be forbidden by role detection) and non-isolation folders inside the reserved isolation areas.

## [0.1.0]

### Added
- Phase 1 (MVP) Rust CLI (`brain`): `init`, `doctor`, `hooks install`, `check --staged`, `check --range`, `capture`, `journal add`, `journal show`, `note new`, `lint`, `brief`.
- Pure-function staged/range guard (`check`) with `HEAD`-sourced policy/gitleaks config, built-in secret scanner, forbidden path protection, immutable source protection, duplicate ULID check, and `AGENTS.md` byte budget enforcement.
- Transparent Git hook dispatcher (`.git/brain-hooks/`) preserving existing global `core.hooksPath` and embedding absolute binary paths for GUI clients.
- Architecture Living Doc (`docs/architecture.md`) and ADRs (`docs/adr/0001`–`0004`).
- Phase 2 (Retrieval & updates): `reindex [--full]`, `find`, `read`, `note update`, `correct`, `supersede`, `retract`, `mv`, `eval`.
- Contentless FTS5 index (`index.db` / separate `sources.db`) under `$XDG_CACHE_HOME/agent-brain/<vault-hash>/` (fallback `.brain/`), with NFKC + camelCase normalization, Japanese bigram + terminal-unigram indexing, identifier dual emission, `pulldown-cmark` H1–H3 chunking, `flock` single writer, `mtime+size` fast path, and verified atomic full rebuild.
- Read-only search with quoted/bound queries, L0→L3 zero-hit relaxation, rank-based RRF across queries × channels, note aggregation, 1-hop `related`, Bi-Temporal `superseded` redirection, on-disk verification before output, and a 1,500-token budget.
- `read` with whole-file SHA-256 `rev` and nonce-on-both-ends `<untrusted_source>` framing for `sources/` and `inbox/`; CAS updates with `local/conflicts/` save-aside (exit code 3); `eval` reporting `recall@5`, `forbid-leak`, and `p95`.
- Phase 3 (Metabolize): declarative machine checks in `_brain/checks/<id>.toml` (`id`, `description`, `scope`, `note_type`, `forbid_regex`, `require_frontmatter`; pure Rust regex + frontmatter checks, no shell execution). `check --staged` / `--range` evaluate the `HEAD`-side definitions (candidate on the first commit; range-start definitions apply to every commit in a range) against changed Markdown and report `custom-check:<id>`.
- `brain reflect --prepare [--budget <tok>]`: fixed-budget packet of unprocessed `inbox/` (nonce-framed excerpts), repeated signals (`pattern:` frontmatter or `lesson`/`mistake`-tagged notes grouped by tag), current skills vs. `limits.max_skills`, and current declarative checks.
- `brain reflect --apply [--file <path>] [--approve] [--by <actor>]`: validates the whole `{ "ops": [...] }` batch before writing anything. `promote_inbox` (note + move original to `local/trash/inbox/`, journaled), `promote_skill` (`.agents/skills/<name>/SKILL.md`, ≥2 existing evidence files, One-In-One-Out against `[limits] max_skills`, default 20), `graduate_check` (≥2 evidence, regex validated; `pending_approval` without `--approve`; with it, writes `_brain/checks/<id>.toml` and freezes `supersede_note` as `status: superseded` + `graduated_to`), `retire_skill` (moves to `local/trash/skills/<timestamp>-<name>`).
- `brain connect claude|codex|antigravity|all`: `.agents/skills/` as SSOT; for Claude, relative symlinks `.claude/skills/<name>` → `../../.agents/skills/<name>` (existing directories and foreign links are kept with a warning, dangling self-links removed), `.claude/skills/` added to `.gitignore`, `CLAUDE.md` (`@AGENTS.md`) ensured.
- Evidence cited by graduated checks (`evidence` in the TOML) and promoted skills (`.agents/skills/<name>/evidence.json`) marks those signals as processed, so `brief` / `prepare` stop re-suggesting them; evidence paths are de-duplicated case- and Unicode-normalization-insensitively.
- `brief` maintenance section now points to `brain reflect --prepare` for unprocessed inbox items and repeated signals, and is prioritized above the project list.
- Release pipeline (`.github/workflows/release.yml`) building `aarch64/x86_64` macOS and Linux archives with `SHA256SUMS.txt` on `v*` tags, plus POSIX `install.sh` with mandatory SHA-256 verification and atomic install.

### Changed
- Refreshed `README.md` with experience-first positioning, 5-minute quick start, closed-loop diagram, and real-world E2E benchmarks; enabled `lto = "thin"` and `strip = true` in `[profile.release]`.
- `reflect --apply`: all skill writes in a batch (`SKILL.md` + `evidence.json`) are one recoverable operation applied before any retirement; retirements reserve a fresh `local/trash/skills/<stamp>-<name>/` holder; existing skill names are matched case/normalization-insensitively for One-In-One-Out; evidence is de-duplicated by file identity (hard links count once) and limited to notes/journal/sources.
- Index schema v2 (`brain reindex` rebuilds automatically): `notes.graduated_to` and a `signals` table. `find` excludes notes graduated to a declarative check instead of reporting a missing successor; `brief` reads signal counts from the index (or a bounded newest-first scan of 200 files when no index exists) and reports `signal_source`.
- `note new --body` accepts values starting with `-` (Markdown bullet lists); the generated `AGENTS.md` shows `--by agent:<name>` in the `note new` example.
- `init` adds `.claude/skills/` to `.gitignore` (symlinks are never committable).
- `check` accepts `BRAIN_ALLOW_POLICY_CHANGE=1` as an alias of `AGENT_BRAIN_APPROVE_POLICY_CHANGE=1`.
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
- Phase 3 review fixes: declarative-check frozen exemption now requires the trusted base to be frozen with an unchanged body, and `note_type` matches the old or new type; scope/path matching uses NFC + case folding with directory boundaries, and case/normalization variants of `_brain/checks/` are rejected; definitions are read as strict UTF-8, compiled once per (path, OID) and cached across a range; an invalid definition left in the trusted base blocks until repaired.
- Operation-log apply/recovery re-validates every path (no absolute, `..`, or symlinked ancestors) and the log directory itself; replacements carry `expect_rev`, so a roll-forward never clobbers later edits (the planned content is saved to `local/conflicts/` instead).
- `connect` only links skills whose directory contains no symlinks and whose `SKILL.md` is a regular file.
- `check`: deleting or weakening a `_brain/checks/*.toml` definition (any change to `id`/`scope`/`note_type`/`forbid_regex`, or dropping a `require_frontmatter` key) is blocked without policy-change approval (`check-deleted` / `check-weakened`); invalid or misplaced definitions (`check-invalid`, unknown keys rejected) are always blocked.
- `check`: gitleaks runs from an isolated source (no worktree `.gitleaksignore`, inline `gitleaks:allow` disabled, external `extend` rejected); config deletion and protection-weakening changes require `AGENT_BRAIN_APPROVE_POLICY_CHANGE=1`; `--range` applies the range-start policy to every commit; forbidden paths are case-insensitive; symlinks/gitlinks, case-colliding and non-UTF-8 paths are rejected; deleting or renaming `journal/events/` files is a violation; unreadable `HEAD` is no longer treated as a first commit.
- File operations refuse to follow symlinks; Markdown and idempotency records are published atomically with a pending state; hooks reinstall is atomic with a re-entry guard; built-in scanner covers binary/UTF-16 content; `brief --json` rejects budgets smaller than the envelope.
