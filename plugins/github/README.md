# GitHub official plugin

Shows the focused terminal repository's pull requests and issues in the sidebar's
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
- **Closed** (`gh pr list --state closed --limit 50` and
  `gh issue list --state closed --limit 50`), grouped into **Closed pull requests** and
  **Closed issues**. Closed rows keep the `pr-<n>` / `issue-<n>` row ids and show
  **Reopen** instead of the open-only actions.
- Toolbar actions: mode picker (**Pull requests** / **Issues** / **Closed**), **Mine**
  toggle (`--author @me` for PRs, `--assignee @me` for issues; applies to closed rows
  too), and **Refresh** (`R`). Mode and Mine are stored per repository under the plugin
  data directory.
- Row actions: **Open in browser** (`o`); **Comment** (`C`) and **Labels** (`l`) on every
  row; for open pull requests, **Checkout** (`c`), **Close** (`x`), **Merge** (`g` — `m`
  is the panel's row-menu key), and **Request review** (`a`); for open issues, **Close
  issue** (`x`); for closed PRs and issues, **Reopen** (`u` — `r` is a host-reserved
  panel key). Close and reopen ask for confirmation and run `gh pr close` /
  `gh issue close` / `gh pr reopen` / `gh issue reopen`; close leaves the item in the
  repository's closed list and reopen returns it to the open list. Close, merge,
  checkout, reopen, comment, request review, and labels refuse with a notice when the
  row is not in the focused repository's cached view (for example after switching
  repositories mid-dialog); reopen checks the closed cache, while comment and labels
  accept any cached row from either the open or closed list.
- **Comment** asks for the body in the panel's text input dialog, then shows a non-danger
  confirmation including the first 80 characters of the body. The body is written once to
  a `0600` temporary file in the plugin data directory, passed by path via
  `gh pr comment <n> --body-file <tmpfile>` or
  `gh issue comment <n> --body-file <tmpfile>` (never `--body` inline), and deleted after
  the action, whether it succeeds or fails. Empty or whitespace-only bodies are refused.
- **Request review** asks for a GitHub login, validates it (`[A-Za-z0-9-]+`, no leading
  hyphen), and runs `gh pr edit <n> --add-reviewer <login>` after a non-danger
  confirmation. Success shows `Requested review from <login>`.
- **Labels** opens a picker titled `Labels on PR #<n>` / `Labels on issue #<n>` with up to
  50 repository labels, ordered current-first (the item's labels alphabetically, then the
  rest alphabetically) so removals stay reachable in large repositories; labels already on
  the item carry the `current` subtitle. Choosing a label not on the item runs
  `gh pr edit <n> --add-label <label>` / `gh issue edit <n> --add-label <label>`; choosing
  one already on it runs `--remove-label <label>`. Each choice confirms with a non-danger
  `Add label <label> to PR #<n>?` / `Remove label <label> from issue #<n>?` dialog, then
  refreshes; one label changes per invocation. Before editing, the action re-fetches the
  item's current labels with `gh pr view <n> --json labels` / `gh issue view <n> --json
  labels` (10 s cap) and decides add-vs-remove from that fresh state; a fetch failure
  refuses with `Could not verify the labels on PR #<n>; try again`, and a stale picker
  whose confirm direction no longer matches the fresh state refuses with a refresh notice
  instead of inverting the action. Only names from the fetched repository label list are
  accepted, allowing any non-empty UTF-8 name up to 100 characters with no leading `-`
  and no NUL, control (`Cc`), or format (`Cf`) characters; free text never reaches `gh`,
  and the label value is passed as a separate argv element. Success shows `Added label
  <label> to PR #<n>` / `Removed label <label> from issue #<n>`. Per-choice confirms
  require plugin 0.4.0+; an older host ignores them, so picking a label applies the edit
  directly.
- **Reopen** runs `gh pr reopen <n>` / `gh issue reopen <n>` and shows
  `Reopened PR #<n>` / `Reopened issue #<n>`.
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
  whole view fetch and label list fetch, 30 s for
  checkout/close/merge/reopen/comment/review/label edits, 10 s for the fresh merge
  and label pre-checks); never through a shell.
- Successful close/merge/reopen/label actions drop the repository's cached PR and issue
  rows (all open/closed and Mine variants) plus the cached label list, show a notice
  (`Closed PR #<n>`, `Merged PR #<n>`, `Closed issue #<n>`, `Reopened PR #<n>`,
  `Reopened issue #<n>`, `Added label <label> to …`, or `Removed label <label> from …`),
  and ask the view to refresh.
- The last successful PR/issue JSON is cached per repository in the plugin data directory
  (`<app-data>/plugin-data/github`) in separate open/closed × all/mine cache files.
  Fetch failures keep the cached rows and show an error line with tokens redacted.
- Repository labels (`gh label list --limit 200 --json name`) are cached per repository
  beside the rows cache in `<key>-labels.json` for 120 s (matching the view refresh
  interval), so each refresh cycle fetches them once; the picker offers at most 50
  choices with the item's current labels first. A label fetch failure leaves the
  view rows usable but refuses the Labels action with a redacted notice.
- Comment bodies are treated as data: they are written verbatim to a private temp file
  and never interpolated into a command line.
- Checkout asks for confirmation, then refuses with a notice when the work tree is dirty
  (`git status --porcelain=v1 -uno`) or a merge/rebase/cherry-pick/revert is in progress,
  before running `gh pr checkout N`.
- If `gh` is missing, the view shows the install hint with an **Open** toolbar action; if
  it is not authenticated, it shows "Run `gh auth login`".
