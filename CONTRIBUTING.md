# Contributing to rex-explorer

Thanks for contributing! This document covers the development environment, build and test
commands, repository layout, and conventions. For architecture and data flow see
[docs/architecture.md](docs/architecture.md); guidance for coding agents lives in
[AGENTS.md](AGENTS.md).

## Development environment

- Rust stable, edition 2024 (see `rust-toolchain.toml`)
- LuaJIT (or a Lua 5.1 compatible runtime) for the Lua adapter and its tests
- macOS or Linux. Windows is not supported: the panel and plugin runtime rely on Unix process
  groups, signals, and executable permission bits.
- [prek](https://prek.j178.dev/) for pre-commit hooks (optional but recommended)

## Build and test

Use the Makefile shortcuts:

```sh
make pre     # fetch dependencies, install the prek hook, run all hooks
make fmt     # rustfmt check on touched Rust files
make lint    # Clippy with warnings denied
make test    # workspace tests + Lua adapter tests
make check   # fmt + lint + test
make build   # release build
```

Or run the individual commands directly:

```sh
cargo build --release --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
luajit lua/tests/test_rex_explorer.lua
```

Tests run with default parallelism. Every test that mutates process env
(`REX_EXPLORER_REX_BIN`, `REX_EXPLORER_GIT_BIN`, ...) must hold its file's env
lock (`EnvGuard`/`ENV_LOCK` in `tests/plugin_behaviors.rs` and
`tests/rex_open.rs`, `REX_BIN_LOCK` in `crates/cli/src/panel/tests.rs`); never
set or remove env variables bare in a new test.

Run shell checks with:

```sh
for f in scripts/*.sh; do sh -n "$f"; done
```

## Git hooks

The repository uses [prek](https://prek.j178.dev/) for pre-commit checks configured in
`prek.toml`: TOML/YAML/JSON syntax, merge-conflict markers, large-file checks, `rustfmt --check`
on touched Rust files, `cargo check`, Lua adapter tests, and `sh -n` on shell scripts.

Rust formatting is enforced incrementally: staged and changed files must be rustfmt-clean instead
of reformatting the legacy files in one pass. Format touched files with
`rustfmt --edition 2024 <files>`; `scripts/check-rustfmt.sh` (also `make fmt`) checks them.

```sh
brew install prek
make pre
```

`make pre` fetches Rust dependencies, installs the pre-commit hook, and runs all hooks once.
The hook runs automatically on `git commit`; CI remains the full gate with Clippy and the complete
test suite.

## Continuous integration

- `.github/workflows/ci.yml` — builds, checks rustfmt on changed files, runs Clippy with warnings
  denied, and runs the workspace test suite on Ubuntu and macOS, plus the Lua adapter tests,
  shell-script syntax checks, `prek run --all-files`, and a RustSec `cargo audit` scan. Third-party
  actions are pinned to commit SHAs; Dependabot updates Cargo and GitHub Actions dependencies
  weekly.
- `.github/workflows/release.yml` — on `v*` tags (or manual dispatch), builds release tarballs for
  Linux x86_64, macOS arm64, and macOS x86_64, uploads artifacts, and publishes a GitHub Release
  with `SHA256SUMS`. Each tarball contains the CLI and plugin binaries, Lua adapter, skill, README,
  and license. `scripts/install.sh` consumes these releases for the one-line install documented
  in the README.

## Repository layout

| Path | Purpose |
|---|---|
| `crates/core` | Domain model, config, discovery, registry; no UI or SQLite dependency |
| `crates/storage` | SQLite persistence, append-only migrations, repositories |
| `crates/cli` | `rex-explorer` binary, CLI commands, sidebar/viewer/status renderers, Git workspace, Rex bridge, history |
| `crates/cli/src/panel` | Panel submodules: model, sessions, render, run loop, `RexClient` worker, input, menu, native menus, files, `git_view`, lifecycle, viewer bridge |
| `crates/cli/src/git_workspace` | Floating Git workspace pane: state, render, input, layer controls, control socket, open path |
| `crates/plugin-api` | Plugin manifest and JSON-RPC protocol types |
| `crates/plugin-runtime` | Plugin discovery, validation, process lifecycle, RPC, contributions |
| `crates/official-plugins` | Git and Tasks plugins |
| `lua/rex-explorer` | Rex Lua action adapter and sidebar lifecycle |
| `lua/tests` | Deterministic Lua adapter tests |
| `plugins` | Official plugin manifests |
| `skill/SKILL.md` | Embedded agent guide (`rex-explorer skill`) |
| `scripts` | `install.sh` (one-line release installer), live Rex verification scripts, and `check-rustfmt.sh` |
| `docs` | Current docs; historical specs and research under `docs/archive` |

## Layer rules

Enforced across the workspace — details in [docs/architecture.md](docs/architecture.md) and
[AGENTS.md](AGENTS.md):

- `core`: no UI, no SQLite. Domain types and pure logic only.
- `storage`: implements the core `ProjectStore` trait over SQLite. Migrations are append-only.
- `cli`: host binary. For live Rex state it shells out to the installed `rex` CLI via the
  `RexClient` trait; it never opens the Rex socket directly.
- `plugin-api` / `plugin-runtime`: no dependency on `cli`.
- Plugins are separate processes speaking line-delimited JSON-RPC 2.0 over stdio; they return
  structured data only.

## Commit conventions

Conventional Commits (`fix:`, `feat:`, `refactor:` ...). Subject in English, imperative, lowercase
after the prefix. Run `make check` before committing, and commit only files you intentionally
changed — leave unrelated dirty files alone.

## Pull requests

CI must be green before merge. Keep PRs focused; split unrelated changes into separate PRs.
Squash merges keep the history one-commit-per-change.
