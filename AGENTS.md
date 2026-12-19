# AGENTS.md

Guidance for coding agents working in this repository.

## What this is

`rex-explorer` is a workspace explorer and project manager for Rex Terminal.
Rust owns the domain model, SQLite persistence, plugin hosting, and the
line-oriented sidebar/viewer renderers. A thin Lua 5.1 adapter
(`lua/rex-explorer/`) registers Rex palette actions and manages sidebar panes.
Read `docs/architecture.md` before making structural changes.

## Commands

```sh
make check   # fmt + lint + test (run this before committing)
make fmt     # rustfmt via scripts/check-rustfmt.sh
make lint    # cargo clippy --workspace --all-targets --locked -- -D warnings
make test    # cargo test --workspace --locked ; luajit lua/tests/test_rex_explorer.lua
```

- Tests run with default parallelism. Every test that mutates process env
  (`REX_EXPLORER_REX_BIN`, `REX_EXPLORER_GIT_BIN`, ...) must hold its file's
  env lock (`EnvGuard`/`ENV_LOCK` in `tests/plugin_behaviors.rs` and
  `tests/rex_open.rs`, `REX_BIN_LOCK` in `crates/cli/src/panel/tests.rs`).
  New env-mutating tests: take the lock first, never set/remove bare.
- Lua adapter tests: `luajit lua/tests/test_rex_explorer.lua` (deterministic
  harness, no Rex app required).
- Hooks: `prek` (rustfmt, clippy, shell checks) runs on commit; `make hooks`
  re-runs them manually.

## Layer rules (enforced)

- `core`: no UI, no SQLite. Domain types and pure logic only.
- `storage`: implements the core `ProjectStore` trait over SQLite.
  Migrations are append-only, one per version, each in its own transaction.
- `cli`: host binary. For live Rex state it shells out to the installed
  `rex` CLI via the `RexClient` trait; it never opens the Rex socket directly.
- `plugin-api` / `plugin-runtime`: no dependency on `cli`.
- Plugins are separate processes speaking line-delimited JSON-RPC 2.0 over
  stdio. They return structured data only and never emit terminal escape
  sequences or touch SQLite.
- Panel side effects go through `RexClient` (production: `SystemRexClient`,
  tests: fakes). One background `ActionWorker` serializes external actions;
  keep the render loop free of blocking work.

## Conventions

- Edition 2024, clippy warnings are errors (`-D warnings`).
- SQL is always parameter-bound; no string interpolation into queries.
- All text rendered to the terminal passes through the shared sanitizers
  `sanitize_terminal_text` / `sanitize_terminal_line`
  (`crates/cli/src/render.rs`) — plugin contributions, session titles,
  branch names, file contents included. Use them at any new output boundary.
- File viewer reads are capped with `File::take(MAX_FILE_BYTES)` (64 KiB)
  after a `metadata.len()` precheck; never `std::fs::read` a whole file
  into memory first.
- Spawned task processes must be killed on timeout (process group), so no
  orphan survives the action.
- SQLite connections set `busy_timeout` (5 s) on open; keep it.
- Lua side: single-quote escaping for shell args, `pcall` guards around Rex
  APIs, errors returned as tables.
- Error handling: `thiserror` enums per crate, `anyhow` only at the CLI
  boundary.

## AGENTS sidebar: how parent-child trees work

The sidebar AGENTS section nests child agents under their parent pane
(`render.rs::render_agents`, `sessions.rs::reconcile_parent_links`).
When debugging "why doesn't my agent show up / nest", check, in order:

1. **Agent detection (`render.rs::collect_agents`)**: a block
   only becomes an AGENTS row if it reports a program state (working /
   blocked / idle) OR is recognized as a coding agent by its logo. A plain
   shell pane is never listed. Panes running `claude`/`omp`/`codex` are
   detected; a bun/js wrapper process may not be.
2. **Pane lifetime**: an agent pane that exits disappears from AGENTS.
   Spawn short-lived agents with `rex split ... --keep-open -- <agent> -p ...`
   so the pane survives after the process ends.
3. **Parent link sources** (`sessions.rs::reconcile_parent_links`): there
   are exactly two creation patterns, and they differ in reliability.
   - **Split from the parent block (reliable)**: `rex split -b
     <parent_block> --split=right --label ChildAgent -- omp`. The child
     pane is created inside the parent's window; the layout tree records
     the split source, so the parent link is direct and stable.
   - **New tab (fragile)**: `rex window new ChildAgent -- omp` creates a
     session-level tab that is NOT created from any parent. Its parent is
     *inferred* from the previous poll's active tab — focus the intended
     parent first and let the panel poll once, or the child may nest under
     the wrong tab. A chain of splits settles into parent -> child order
     via `choose_parent_candidate`; the `rex-extensions/sshtab`
     source-pane inference feeds the same field.
4. **Agent process mode**: `omp -p "..."` is print mode — no TUI, only a
   bare `Working...` until the report prints, then the process exits and
   the AGENTS row disappears. For a child whose analysis must stay
   visible, run interactive mode with an initial prompt:
   `-- omp "analyze ..."` (full TUI, live progress, stays until closed).
5. **Feedback to the parent**: a spawned child agent must report back —
   end the dispatch prompt with an explicit two-step step:
   `完成后执行 rex send -b <parent_block> "<结果摘要>" && rex send-key -b <parent_block> enter`.
   `rex send` alone only fills the parent's composer input; without the
   follow-up `enter` key the parent never processes the message. Without
   feedback at all the child finishes silently and the parent never
   learns the result (Rex does not push child completions to parents).
   The parent block ID is known at dispatch time; pass it in the prompt.
   Avoid double quotes inside the message to keep the child's shell
   escaping simple.
6. **Refresh cycle**: the per-session leader panel follows Rex events and
   writes the session snapshot immediately; followers wake on the snapshot
   generation within ~250 ms. History metadata is polled every 2 s with a
   60 s full-scan fallback. The `--refresh` tick remains the fallback when
   the event stream is unavailable; if the stream is down, wait a cycle
   before concluding a bug.
7. Old/bad parent data is defended in `render_agents`: parent cycles are
   broken and those nodes become roots instead of disappearing.

## Commit style

Conventional Commits (`fix:`, `feat:`, `refactor:` ...). Subject in English,
imperative, lowercase after the prefix. Run `make check` before committing;
commit only files you intentionally changed — leave unrelated dirty files
alone.
