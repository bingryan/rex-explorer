---
name: rex-explorer
description: Query registered projects, repository health, and live Rex sessions from the rex-explorer CLI. Use for questions like which projects are registered, which repos are dirty, which Rex sessions/tabs are open, or what a project's status is.
---

# rex-explorer

Read-only queries are safe to run without asking. Commands print JSON with
`--format json` where supported; `panel --snapshot` always prints JSON.

## Projects and repositories

- `rex-explorer list --format json` — every registered project, with
  availability, favorite flag, root path, open-session snapshot, and
  repositories (branch/dirty/exists). Add `--facts` for plugin-contributed
  subtitle/detail fragments.
- `rex-explorer info <name-or-id> --format json` — one project record.
- `rex-explorer status --project <name-or-id> --color=never` — the plain-text
  project status pane: repositories, branches, dirty counts, plugin sections.
- `rex-explorer search <term> --format json` — match project names.
- `rex-explorer files --project <name-or-id> --format json` (or `--session
  <session>` for the stored panel selection; optional `--query <text>`) —
  read-only list of the project root's relative file paths for quick-open,
  capped at 2,000 with `total`/`truncated`. Hidden entries stay out and
  `.gitignore` is not applied.

## Setup and discovery

- `rex-explorer doctor` — verify the setup end-to-end: Rex loaded the
  actions, running panels match the configuration, the binary is on PATH,
  and the tab-backfill lock directory is usable. Exits 1 on failure. Run
  this first when the sidebar or actions misbehave.
- `rex-explorer discover` — scan configured discovery roots; prints
  candidates only, registers nothing.
- `rex-explorer refresh` — re-check availability of registered projects.
- `rex-explorer config` — show the effective configuration.

## Live Rex sessions

- `rex-explorer panel --snapshot` — JSON snapshot of the panel's data:
  `sessions` (labels, tabs/windows, block records, raw Program Status
  `status` strings, titles, logos, first-seen timestamps), `agents`
  (flattened agent blocks with `block_id`, `parent_block_id` — explicit or
  inferred from split/tab layout — raw `status`, logo and timestamps),
  `projects`, `selected_project`, and `selected` project details.
- The raw `status` values are `idle`, `working`, `done`, `blocked`, `error`;
  the UI displays `blocked` as `needs you`, `error` as `failed`, and groups
  sessions by urgency. Unknown/absent status is preserved as-is.
- Do not treat a cached open-session snapshot as a liveness claim; the
  `sessions` field of `panel --snapshot` is the live Rex list.

## Git (read-only queries)

All of these are read-only and safe to run for inspection:

- `rex-explorer git status --repo <path> --format json` — repository root,
  git dir, HEAD (`branch`/`detached`/`unborn`), upstream ahead/behind, and
  staged/unstaged/untracked/conflicted paths with line stats.
- `rex-explorer git log --repo <path> [--limit N] [--skip N] [--all] --format json`
  — one page of `--date-order` commits (default limit 200) plus `refs`,
  `head`, and `has_more`.
- `rex-explorer git show --repo <path> --sha <oid> --format json` — one
  commit with its body and changed files (merges diff against first parent).
- `rex-explorer git refs --repo <path> --format json` — HEAD, local/remote
  branches, tags, and stashes.
- `rex-explorer git worktrees --repo <path> --format json` — worktrees with
  per-worktree dirty and upstream summaries.

`Agent-aware Git (transcript attribution, never from commit author; no
repository writes): `rex-explorer agent panes`, `agent commits --repo
<path>`, `agent attribution --repo <path> <sha>`, `agent sync` (JSON
contract in `docs/cli-json.md`).

`rex-explorer git-workspace-open --session <id> --repo <path> [--view
changes|file-diff|graph|commit|worktrees|checkout] [--sha <oid>] [--file <path>]
[--side staged|unstaged] [--worktree <path>] [--worktree-action remove]
[--branch <name>]` opens or reuses the floating Git workspace layer in the
user's Rex window and prints JSON (`layer_id`, `block_id`, `created`). It is a
UI action, not a Git write.

Git writes (stage, unstage, discard, commit, amend, revert, cherry-pick,
checkout, sync, worktree add/remove/prune) happen only through the workspace
pane with user confirmation; there is no CLI write surface. Agents should
run plain `git` themselves and never force; the sidebar/workspace is for the
human. User docs: `docs/git-workspace.md`.

## Local session history

- `rex-explorer history [--limit N] [--format json]` — recent local agent
  sessions (Claude Code, Codex, omp, Goose, grok, droid, opencode, cline)
  found read-only under their local stores. Each row has `agent`, `cwd`,
  `title` (first user prompt or custom title), `last_active` (Unix seconds),
  `tokens`, `cost`, `model`, and `id`. The panel's `HISTORY` preview shows
  five newest rows while keeping at least one row for each agent with
  transcripts; clicking a Claude/Codex row resumes that transcript in a new
  Rex window (`claude --resume <id>` or `codex resume <id>`) and
  switches/focuses it. `panel --snapshot` includes a `history` array.
  Searching history sessions is not implemented yet.

## Source and docs

- Repository: the directory containing this skill file.
- Repo work guidance: `AGENTS.md` (commands, layer rules, conventions, the
  sidebar AGENTS parent-child tree playbook).
- Human docs: `docs/architecture.md`, `docs/right-sidebar.md`,
  `docs/panel-mouse.md`, `docs/cli-json.md`, `docs/git-workspace.md`,
  `docs/git-workspace-design.md`.
- Mutating commands (`add`, `remove`, `rename`, `favorite`, `open`, `open-file`,
  `repo`) change the user's registry or Rex state; ask before running them.
  `open-file` opens a project file in the session's viewer pane.
