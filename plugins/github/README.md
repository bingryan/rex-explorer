# GitHub official plugin

Shows the focused terminal repository's open pull requests and issues in the sidebar's
**Plugins** tab (Tab4).

## Requirements

- The [GitHub CLI](https://cli.github.com) on `PATH` as `gh`.
- Authenticated with `gh auth login`. GitHub.com and GitHub Enterprise hosts known to
  `gh auth status --hostname <host>` are supported; other remotes show
  "Not a GitHub repository".
- The repository remote is read from the focused terminal context, preferring `upstream`,
  then `origin`, then the first remote.

Install and enable the bundled plugin:

```sh
rex-explorer plugin install github
```

Installing resolves the bundled manifest by id and approves the manifest's env passthrough
names (`GH_TOKEN`, `GITHUB_TOKEN`, `GH_HOST`, `GH_ENTERPRISE_TOKEN`); re-running
`rex-explorer plugin enable github` re-approves after a manifest change. Tokens are never
logged, and any token-shaped string in error messages is redacted.

Re-run `rex-explorer plugin install github` after an upgrade to get the newly bundled version.

## What it shows

- **Pull requests** (`gh pr list --state open --limit 50`), grouped in this order:
  Needs review, Changes requested, Approved, Draft; rows sorted by `updatedAt`.
  Subtitles show `author · head → base · age`, with badges for Draft, Approved,
  Changes requested, Checks failed/pending/passed, Conflicts, and up to three labels
  plus `+N`.
- **Issues** (`gh issue list --state open --limit 50`), one Open group with
  `author · N comments · age` subtitles and labels.
- Toolbar actions: mode picker (**Pull requests** / **Issues**), **Mine** toggle
  (`--author @me` for PRs, `--assignee @me` for issues), and **Refresh** (`R`). Mode and
  Mine are stored per repository under the plugin data directory.
- Row actions: **Open in browser** (`o`); for pull requests, **Checkout** (`c`),
  **Close** (`x`), and **Merge** (`g` — `m` is the panel's row-menu key); for issues,
  **Close issue** (`x`). Close asks for confirmation and runs `gh pr close` /
  `gh issue close`; it leaves the PR or issue in the repository's closed list. Close,
  merge, and checkout refuse with a notice when the row is not in the focused
  repository's cached view (for example after switching repositories mid-dialog).
- **Merge** is a danger-confirmed action that runs `gh pr merge --merge` (a merge commit;
  no squash/rebase, no auto-delete-branch) on the repository. Before merging it refuses
  when the cached row says `Conflicts`, or when a fresh
  `gh pr view --json state,mergeable,reviewDecision` (10 s cap; a timeout refuses with
  "Could not verify the PR's status in time; try again") reports the PR is not open,
  conflicting, or still computing mergeability. A merge does not touch the local tree, so
  it neither requires a clean work tree nor checks local operation markers. Failures show
  `gh`'s redacted stderr.

## Safety and caching

- `gh` and `git` are always invoked as argv with bounded timeouts (18 s for the
  whole view fetch, 30 s for checkout/close/merge, 10 s for the fresh merge pre-check);
  never through a shell.
- Successful close/merge drops the repository's cached PR and issue rows, shows a notice
  (`Closed PR #<n>`, `Merged PR #<n>`, or `Closed issue #<n>`), and asks the view to
  refresh.
- The last successful PR/issue JSON is cached per repository in the plugin data directory
  (`<app-data>/plugin-data/github`). Fetch failures keep the cached rows and show an
  error line with tokens redacted.
- Checkout asks for confirmation, then refuses with a notice when the work tree is dirty
  (`git status --porcelain=v1 -uno`) or a merge/rebase/cherry-pick/revert is in progress,
  before running `gh pr checkout N`.
- If `gh` is missing, the view shows the install hint with an **Open** toolbar action; if
  it is not authenticated, it shows "Run `gh auth login`".
