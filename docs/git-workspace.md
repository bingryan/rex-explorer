# Git workspace

User guide for rex-explorer's built-in Git surfaces: the **Git view** in the
sidebar (`Tab3`) and the floating **Git workspace** pane. For internals,
protocols, and the phase history see
[git-workspace-design.md](git-workspace-design.md). For the JSON contract of
the read-only Git CLI commands see [cli-json.md](cli-json.md).

The sidebar never writes Git state. Every Git write runs in the floating
workspace pane, behind a native Rex confirmation dialog where the operation
is destructive or rewrites history.

## Opening the workspace

Three entry points open or reuse the same floating layer:

- **Palette**: `explorer_git_open` ("Git: Open Workspace") opens the floating
  workspace for the focused terminal's repository (any path inside the work
  tree). The optional `args.view` chooses the initial view (default
  `changes`; for example `graph`, `reflog`, or `worktrees`), and optional `args.sha`,
  `args.file`, and `args.side` supply the commit/file/side arguments for
  views such as `commit` and `file-diff` (the CLI validates the oid, path,
  and side). Views needing a branch (`checkout`) are opened with
  `git-workspace-open`.
- **Sidebar `Tab3`**: the Repository name/branch rows, the CHANGES `+N more`
  row, file rows (directly on that file's File Diff), commit rows (Commit
  Detail), the COMMITS tail row (Commit Graph), branch/tag rows (Commit
  Detail), the WORKTREES `+ New worktree…` row (Worktrees view with its
  New-worktree dialog chain), initialized `SUBMODULES` rows (opening that
  submodule as its own repository), the `Fetch · Pull · Push` links, and the
  in-progress marker all route through the same open path.
- **CLI**: `rex-explorer git-workspace-open --session <id> --repo <path>`
  (see [CLI](#cli) below).

There is one workspace layer per Rex window, labelled `rex-explorer git`. A
reused layer is restored if minimized, focused, and navigated over its
control socket. A second workspace is never created in the same window.
Closing the layer ends its pane process; a reopened layer starts at the
saved bounds.

### Layer controls

| Control | Effect |
|---|---|
| Drag the title row | Move the layer (resizes through `session.resize_layer`) |
| `—` on the title row | Minimize the layer (the pane keeps running) |
| `⤢` on the title row | Maximize to the window, or restore the saved bounds |
| `✕`, `q`, or `Esc` | Close the layer |
| Corner resize / Rex native close | Resize is native (SIGWINCH repaint); `Cmd+W` closes natively |

Bounds are saved as a UI preference 500 ms after a drag or resize settles
(one shared preference, not per repository). The default bounds sit beside
the sidebar (right, left, or no sidebar).

## Sidebar Git view (`Tab3`)

Click the Git toolbar icon (`\u{e702}`) to show `Tab3`. The repository is the
focused terminal's cwd resolved to its work-tree root, else the selected
project's root; a non-repo shows `not a git repository`. Git probes run on a
background worker, gated by a process-free repository stamp; the dirty
status re-probes on a 5 s timer and on focus return.

| Section | Content | Click |
|---|---|---|
| `REPOSITORY` | Repository name, branch (detached short SHA or `unborn <branch>`), nonzero `↑ahead ↓behind`, dirty count, in-progress marker, and a quiet `Fetch · Pull · Push` row | Name/branch/in-progress rows open the workspace Changes view; sync links route Fetch/Pull/Push to the pane over the control socket |
| `CHANGES` | Group counts plus up to 10 files (`kind path +a −d`); the workspace's selected file is bold | Heading folds/unfolds; a file row opens its File Diff with its side; `+N more` opens the workspace Changes view |
| `COMMITS` | First 20 commits of HEAD as a compact graph (4-lane cap), 5-row preview | Commit row opens Commit Detail; the dim tail row (`+N more in graph ›`, or `open graph ›` when 5 or fewer; shortened on narrow panes) opens Commit Graph |
| `BRANCHES` | Local then remote branches, 2-row preview; current bold with `●`; upstream `↑a ↓b` when nonzero | Non-current local branch row routes a checkout confirmation to the workspace; current/remote rows open that tip's Commit Detail; right-click or `m` opens the branch menu (non-current local: Compare with current…, New branch from here…, Rename…, Delete…, Set upstream…, Merge into current…, Rebase current onto…; current local: New branch from here…, Rename…, Set upstream…; remote: New branch from here…). Menu choices only route to the workspace pane |
| `SUBMODULES` | Hidden entirely when the repository has no gitlinks; rows show `path`, a state chip (`uninitialized`, `moved`, `conflict`, `dirty`, `ok`, or `not checked`), short `recorded → checked-out` SHAs when moved, and a dim `run git submodule update --init` hint on uninitialized rows | Heading folds/unfolds; an initialized row opens the submodule as its own repository in the Git workspace (re-rooting through the socket `switch repo` path); right-click or `m` opens the native menu: Open in Git workspace, Open in new tab, Copy path; uninitialized rows offer only Copy path |
| `WORKTREES` | Always shown; 3-row preview (folded by default when the repository has only the main worktree, expanded by default otherwise); expanded content ends with a dim `+ New worktree…` row | Heading folds/unfolds; a row switches the workspace to that worktree (Changes view); `+ New worktree…` opens the workspace Worktrees view and starts its New-worktree dialog chain; right-click or `m` opens the native menu: Open in new tab (`rex window new` in the same session), Remove… (clean, non-main, non-current only; routed to the workspace confirmation), Copy path |
| `TAGS` | 2-row preview `name short-sha` | Click opens Commit Detail; right-click or `m` opens the native menu (Open commit, Push tag…, Delete local tag). Menu choices only route to the workspace pane |
| `STASHES` | Folded by default, `stash@{n} message time` | Click opens Stash Detail; right-click or `m` opens the native menu (Apply, Pop, Drop…, Branch…) |

`+N more` / `◂ show less` rows expand and collapse the BRANCHES, TAGS, and
WORKTREES previews; fold state is in memory. WORKTREES starts folded only
when the repository has the main worktree alone (and no prunable entry), so
the first `+ New worktree…` row is one click away; its summary probes run
only while the section is expanded. `SUBMODULES` is read-only and computed
on the `RepoStamp` change with the other header sections (not on the 5 s
dirty-status tick): gitlinks come from `ls-files -s`, names/URLs from
`.gitmodules`, and initialized work trees are probed within a shared 5 s
budget (nested submodules only under an initialized parent, capped at depth
3 and 200 entries; remaining rows read `not checked`). It never runs
`submodule update/init/sync/foreach` and never fetches. Mouse wheel and
PageUp/PageDown scroll the Tab3 sections; the toolbar stays fixed.

## Workspace views

The title row shows the icon, view name, repository, branch, and the `— ⤢ ✕`
controls. Every view keeps a one-line footer of available action hints; a
result notice replaces it briefly.

### Changes

Grouped `Staged / Unstaged / Untracked / Conflicted` rows with
`status path +a −d`; the selected file's diff preview appears below. A
clean work tree shows `working tree clean`; only actions valid for the
selected row/side are offered. Gitlink (submodule) rows show a `submodule`
marker and the recorded/checked-out short SHAs (`submodule c123456 →
d789abc` when they differ) instead of line stats, and their preview shows
the same submodule summary instead of a text diff; `Enter` (or Open
submodule) opens the submodule as its own repository in the workspace
(falling back to a `run git submodule update --init` notice when it is not
initialized).

Actions: **Stage**, **Unstage**, **Discard…**, **Commit…**, **Amend…**,
**Open diff**, conflict-resolution actions (see below), and (in File Diff)
**History**, **Blame**, **Back**. The Changes header also carries
`Fetch · Pull · Push · Fetch all`, a `Worktrees` link, `Stash…`, and
`Set upstream…` when the current branch has no upstream.

- `Stash…` opens a picker for `Stash tracked changes`,
  `Stash including untracked` (`-u`), or `Stash staged only` (`--staged`,
  hidden when git is older than 2.35), then an optional message input
  (empty is allowed), and runs `git stash push [-u|--staged] -m <msg>`.
  Ignored files are never stashed (`-a` is not offered); nothing to stash
  is refused.
- Stage and Unstage act on the selected file immediately (no dialog).
- Discard is offered only for unstaged rows; it confirms the file count,
  restores tracked work-tree changes, and never touches untracked files.
- The diff preview shows the exact git hunks for tracked work-tree pairs;
  each hunk header carries `Stage hunk · Discard hunk…` (Unstaged) or
  `Unstage hunk` (Staged) links.
- Files that cannot be patched by hunk (binary, mode-only, rename/copy,
  submodule, conflicted, untracked, or a diff over 4 MiB) show a whole-file
  reason next to the actions and no hunk links.
- Commit is enabled when something is staged: an input dialog asks for the
  message, then a confirmation shows the staged count and subject. When
  amend is available and something is staged, Commit first asks `New commit`
  or `Amend <sha> <subject>`.
- Amend is offered for a born, non-merge HEAD with no operation in progress.
- Open diff opens the selected file's File Diff view; on a submodule row
  the action reads Open submodule and opens that submodule's repository in
  the workspace (Changes view).
- Untracked rows have an `m` or right-click menu: `Add to .gitignore…` or
  `Add to local exclude…`, then `This file` or `All *.ext` (the extension
  choice appears only when the basename has an extension). The pane appends
  the rule through the `GitWriter` under the repository lock: exact duplicate
  lines return already-present without writing, existing lines, file mode and
  CRLF/LF style are kept, a missing trailing newline is added, symlinked or
  non-regular targets are refused, and literal file/folder patterns escape
  `*?[\`, leading `#`/`!`, and trailing spaces (`/a/[x].txt` ->
  `/a/\[x].txt`). The notice reads `Added /a.txt to .gitignore`,
  `/a.txt already in .gitignore`, or the same with `local exclude` for
  `.git/info/exclude`; when tracked paths still match it appends
  `1 tracked file still matches — ignore has no effect until you untrack them
  (git rm --cached)` (or `N tracked files` for more) and never runs
  `git rm --cached` itself.

Conflicted rows replace Stage/Unstage/Discard with kind-specific actions:

- Both sides present (`UU`, `AA`): `Keep <ours>`, `Keep <theirs>`,
  `Mark resolved`. `Keep …` is a non-danger confirmation that replacing
  the working-tree file with that side loses manual edits; `Mark resolved`
  confirms when the file still has (or may have, for binary/oversized files)
  conflict markers; `Keep file` refuses a missing working-tree file with
  `file is missing — use Delete file`.
- One side deleted/added (`DU`, `UD`, `AU`, `UA`): `Keep file` and
  `Delete file` (danger confirmation). Both deleted (`DD`): `Delete file`.
- Every conflict whose file exists offers `Open in editor`.
- Side labels come from the in-progress operation: merge uses the current
  branch and `MERGE_HEAD`'s branch (from `MERGE_MSG` or `git name-rev`,
  preferring the remote-tracking ref for `git pull`'s `of <url>` message)
  or short SHA; rebase uses the upstream being rebased onto (local branch
  that is the upstream of `head-name`'s branch, the upstream ref itself,
  any local branch at `onto`, then a remote-tracking ref at `onto`, else
  short SHA) and the replayed branch from `head-name` (so ours is the
  upstream, theirs is your commit); cherry-pick uses the current branch and
  the picked commit's short SHA + subject, revert labels theirs
  `revert <short sha> <subject>`. With no operation in progress
  (`merge --squash`, `cherry-pick -n`, `stash pop`/`apply`, `checkout -m`)
  ours is `HEAD (<branch>)` and theirs is `squash: <branch>` when
  `SQUASH_MSG` names a squashed commit (branch at that commit, else short
  SHA), otherwise `incoming / local changes`; keeping HEAD warns that the
  other side's changes in this file are discarded (uncommitted changes are
  lost; changes from a commit can be recovered from it). `Mark resolved`
  when the marker scan is unknown (binary, larger than 8 MiB, or missing)
  says it couldn't check and, for a missing file, that this stages the
  file's deletion. Labels are truncated in the middle at 24 characters, and
  equal labels get short SHAs appended.
- `o` keeps the ours side, `O` keeps the theirs side, `a` marks resolved,
  `e` opens the editor, and `m` or right-click opens the full conflict menu
  (`Keep …`, `Mark resolved`, `Open in editor`). On one-sided conflicts the
  side keys map to keeping the remaining file or deleting it: keeping the
  side that has the file is `Keep file`, choosing the deleted side is
  `Delete file`.
- The diff preview shows the working file with conflict marker lines
  (`<<<<<<< `, `=======`, `>>>>>>> `) highlighted in the palette's
  light/dark-aware warn colour.
- Resolving the last conflict shows `all conflicts resolved — Continue is
  available` in the footer once an in-progress operation can continue.
- `Open in editor` runs `$VISUAL` or `$EDITOR` (first non-empty usable
  value; split on whitespace without a shell; the first word must resolve
  on PATH) with the absolute file path in a Rex split beside the workspace,
  cwd = worktree root, label `edit <file>`. With no usable editor
  (unset or unresolvable) it shows `no usable $VISUAL/$EDITOR` and opens
  the working-tree file in the read-only viewer split (`rex-explorer view
  --diff --root <root> <path>`); a missing working-tree file shows a notice
  only. A conflict action whose kind changed since render aborts with
  `conflict changed — review again` and refreshes.

### File Diff

One file, one diff pair, full scroll. A work-tree pair keeps the Changes
actions (Stage / Unstage / Discard… / Back, according to its side). A
revision pair (from a commit or compare) is read-only: only Back is offered.

Conflicted pairs offer the same conflict actions as Changes (Keep
ours/theirs, Mark resolved, Open in editor, or Keep file / Delete file) and
highlight conflict-marker lines in the preview in the warn colour.

For a tracked Unstaged or Staged pair the hunks come from `git diff
--no-color --no-ext-diff -U3` (`--cached` for Staged), so the header text
and hunk boundaries are git's exact unified-diff output with syntax
highlighting and the existing colours kept. Each hunk header has quiet
links: Unstaged `Stage hunk · Discard hunk…`, Staged `Unstage hunk`.

Line selection in File Diff:

- Click a `+` or `-` line to toggle it; shift-click extends the selection
  from the anchor to the clicked line. `↑/↓` (or `j/k`) move a cursor over
  changed lines; `space` toggles the cursor line; `a` selects the whole
  current hunk; `Esc` clears the selection (a second `Esc` closes the
  layer; `q` always closes); `s`, `u`, and `d` stage, unstage, or discard
  the selected lines, or the hunk under the cursor when nothing is
  selected. The header action links still act on the whole file.
- Selected lines show the palette's `▎` marker in a one-cell gutter, the
  cursor shows `›`; colour is never the only signal.
- Unselected `+` lines are dropped and unselected `-` lines become context
  when a minimal patch is built (the `git add -p` edit rule), headers are
  recounted, and `\ No newline at end of file` is preserved. `Discard`
  opens a danger confirmation (Cancel first) whose detail lists the lines
  that will be lost.
- Every action carries a hash of the diff it was built from. Under the
  repository lock the diff is re-run and the action aborts with `file
  changed, refresh and try again` if it changed; `git apply --check` runs
  first and any git failure is shown without changing anything. Patch bytes
  go to stdin, never a temporary file in the repository.
- After an action the view refreshes and keeps the cursor near the same
  hunk; the sidebar CHANGES counts update through the generation bump.
- Whole-file only (no hunk links, with the reason shown): binary, mode-only,
  rename/copy ("stage the whole file"), submodules, conflicted files,
  untracked files (use Stage for the whole file), and diffs larger than the
  4 MiB patch cap.
- Large files still show a real diff. Whole-file comparison reads each side
  up to 64 KiB; when either side exceeds that, the rows come from `git diff`
  instead, which returns only the changed lines plus three lines of context.
  Views without actions (Commit Detail, History, Stash, Compare, Branch
  Compare) always render those hunks. The patch command itself is capped at
  4 MiB: hunks that arrived are shown, a note marks the truncation, and line
  actions stay disabled because a re-run would return the same clipped
  output.

### Commit Graph

Paged `--date-order --all` history (200 commits per page, loading the next
page as the selection nears the end, capped at 2,000 commits). Rows carry
real DAG lanes (up to 10 lanes, gap columns when deeper), inline ref chips
(`HEAD` bold, local branch cyan, tag yellow, remote dim), relative time and
short SHA on wide panes, and a bottom detail strip for the selected commit.
The footer reports `loading more…`, `end of history`, or `shallow history`.

Filters narrow the history with Git-side commit limiting: `f` opens a
picker for `Author…`, `Path…`, `Since…`, `Until…`, `Contains text (-S)…`,
and `Clear all`; each choice (except Clear all) opens a text input (Path
expects a repo-relative path). Author matching is case-insensitive and
literal (regex characters such as `.` and `[x]` match themselves); `-S`
searches literal added/removed text and never enables `--pickaxe-regex`;
paths are passed literally after `--`; dates must be `YYYY-MM-DD` or a
relative `N days|weeks|months ago` expression (at most four digits) and are
validated before querying; ISO dates cover the whole day (`00:00:00` for
since, `23:59:59` for until), and author/`-S` values reject newlines. The
Path input prefills the file selected in the previous view (Changes or File
Diff), falling back to the existing path filter. Active filters render as
a chip row under the toolbar (`author: x ✕`, `path: a/b ✕`, `since: … ✕`,
`until: … ✕`, `contains: … ✕`, with a `Clear` link); clicking a chip's `✕`
removes that filter and `Clear` removes all. Changing a filter resets
paging to the first page. A filtered page runs with the longer 20 s query
timeout, shows `Searching…` in the footer with a clickable `Cancel` while
loading, and displays `Commit Graph · filtered view` in the title.
Cancelling latches the search paused and shows
`Search cancelled · Load more`; refresh, a filter change, or clicking
`Load more` resumes loading. Leaving Graph cancels an in-flight filtered
page silently: returning continues paging or reloads the first page
without showing `Search cancelled`; unfiltered pages are left to finish.
With a path filter Git uses its default history simplification
(`--full-history` off) and `--parents`, so lanes follow the rewritten
parents; author/date/`-S` filters (alone or combined with a path) drop
parents outside the loaded set, re-pruned whenever a page arrives so a
parent loaded later reconnects and lanes stay narrow. The client-side `/`
search still filters the loaded pages.

| Key / control | Action |
|---|---|
| `Enter` | Open details (Commit Detail) |
| `x` | Reset current branch to here… |
| `f` | Filter graph (Author / Path / Since / Until / Contains text / Clear all) |
| Click a filter chip `✕` / `Clear` | Remove that filter / clear all filters |
| Right-click a commit row or `m` | Commit row native menu (`Create tag here…`, `Tag <name>…` for each tag on the commit, `Reset current branch to here…`, `Cancel`) |
| `y` | Copy SHA |
| `/` | Find commit (subject, author, or SHA prefix) |
| `n` | Next match |
| `g` | Open Reflog (HEAD) |
| Click a local branch chip | Route a branch-checkout confirmation to the pane |
| Click or right-click a tag chip | Tag menu (`Push tag to <remote>…`, `Delete local tag`, `Copy name`, `Cancel`) |
| Click a remote chip | Not a checkout target |

The header carries `Open details · Compare… · Copy SHA · New branch here…
· Reflog · Fetch · Pull · Push · Fetch all` as width allows. Filtered views
add `· filtered view` to the title. `Reflog` (or
`g`) opens the Reflog view for HEAD. An attributed commit
shows an agent badge after the subject: the agent's brand glyph and name in
its brand colour when the agent has a verified mark (name only otherwise),
then the 8-character session label in dim metadata colour; bold while the
session is live, dim with `(closed)` after the session once it is not;
unattributed commits show nothing. Under width pressure the badge drops the
glyph first, then the session label, then `(closed)`, keeping the agent name
last. Clicking the badge opens Session Changes.

### Reflog

Newest-first reflog for `HEAD` or a local branch, 200 entries per page
(loading the next page as the list nears the end). The header shows the ref
selector (`HEAD ▾`); clicking it opens a picker of `HEAD` plus the local
branches. Rows carry the selector (`HEAD@{0}`), a coloured action chip
(`checkout`, `commit`, `amend`, `reset`, `rebase`, `merge`, `pull`,
`cherry-pick`, or `other`, parsed from the reflog message), short SHA,
reflog message, and relative age on wide panes. Entries whose object has
been pruned render dim with `gone` and only offer Copy SHA. A missing
reflog (new repository or `core.logAllRefUpdates=false`) shows the reason
instead of rows. Stash reflogs are excluded (`refs/stash` is refusal, the
Stash Detail view covers them).

| Key / control | Action |
|---|---|
| `Enter` / `Open commit` | Open the entry's commit in Commit Detail |
| `Create branch here…` | Existing branch-create dialog with the entry SHA as start point |
| `Checkout` | Existing detached-checkout confirmation for the entry SHA |
| `Reset current branch to here…` | Existing Soft / Mixed / Hard reset flow (same safety and confirms) |
| `y` / `Copy SHA` | Copy the full entry SHA |
| `m` or right-click a row | Native row menu with the same available actions |
| Click the header `HEAD ▾` | Picker of `HEAD` and local branches |
| `b` / Backspace | Back along the navigation stack |

The view is read-only; branch creation, checkout, and reset only run through
the existing locked dialog flows, and there is no reflog expire/delete
operation. Entry points: the Commit Graph toolbar `Reflog` link and `g` key,
the palette (`explorer_git_open` with `view = "reflog"`), and
`git-workspace-open --view reflog`.

### Commit Detail

Subject, author/date/SHA, refs, parents as links, body, changed files with
stats (merge commits diff against the first parent with a `changes vs first
parent` note), and a read-only diff preview of the selected file. A
separate asynchronous signature check runs when Commit Detail opens
(`git log --no-show-signature -1 --format=%G?%x00%GS%x00%GK%x00%GF%x00%GG
<sha>`, 5 s timeout; cached by commit oid across refreshes) and adds a
label to the author line: Good (`G`, ok colour, with the signer), Bad
(`B`, error), unknown validity (`U`, warn), expired signature/key
(`X`/`Y`, warn), revoked (`R`, error), or muted `signature: unavailable`
for a signature that cannot be checked (`E`, a `B` without verifier
output, or a missing/failing gpg/ssh verifier); unsigned commits show
nothing. An attributed commit also
carries an agent badge after the SHA (with the same session label) and an
`Agent` line with the agent's brand glyph and name (when the agent has a
verified mark), the 8-character session label, and `live`/`closed`;
clicking either opens Session Changes.

Actions:

- `Copy SHA`, `Open diff`, `Go to parent <short-sha>` (one per parent),
  `Back`, `New branch here…`.
- `Amend…` when this is HEAD and amend is offered; disabled with the reason
  in the hint line when HEAD is pushed or tagged.
- Secondary actions: `Compare with HEAD` (`<commit>..HEAD`), `Compare with
  working tree` (`<commit>..working tree`), `Revert…`, `Cherry-pick…`,
  `Checkout…` (detached HEAD).
- `Create tag here…` (also in the Commit Graph row menu, `m` /
  right-click): input a tag name, then an optional message (empty creates a
  lightweight tag; a message creates an annotated tag with the message sent
  on stdin with `--cleanup=verbatim` so `#` lines are kept). The name is
  validated with `git check-ref-format refs/tags/<name>`; empty, leading `-`,
  `@{`, and existing tag names are refused. Under `tag.gpgSign=true`, a
  lightweight (empty-message) create is refused with a hint to enter a
  message for a signed annotated tag. The success notice names the tag and
  target short SHA. When the commit already has tags, the same `m` /
  right-click Commit menu lists a `Tag <name>…` entry for each tag that opens
  that tag's action menu (push, delete, copy).
- Tag chips on the refs row (and in the Commit Graph) open the tag menu:
  `Push tag to <remote>…` (the branch's upstream remote, else `origin`;
  a remote picker ordered with the default first when several remotes
  exist; runs `git push --no-follow-tags <remote>
  refs/tags/<name>:refs/tags/<name>` with progress and a clickable Cancel),
  `Delete local tag` (danger confirmation
  naming the commit subject and short SHA and stating that remote copies
  are not deleted), and `Copy name`. Deleting reads the raw
  `refs/tags/<name>` object id when the confirmation opens and deletes with
  an atomic compare-and-delete (`git update-ref -d refs/tags/<name>
  <old-oid>`); it refuses if the tag moved or was re-annotated at the same
  commit (`confirm again`).
- `Reset current branch to here…` (also `x`): opens a Soft / Mixed / Hard
  picker with one-line explanations (`keep changes staged`, `keep changes
  unstaged`, `discard all tracked changes`). Soft and Mixed confirm with
  the branch (or `detached HEAD`), target short SHA, subject, and how many
  commits leave the branch. Hard is a danger confirmation listing how many
  unique files are lost (staged/unstaged breakdown), plus conflicted file
  count and any resolution in them lost, `N submodule changes: recorded
  commits reset, submodule work trees untouched.`, and stating that
  untracked files are kept; detached HEAD confirms say `detached HEAD moves;
  no branch changes`. The preview is recomputed after the mode pick, then
  HEAD/status/index and work-tree hashes of modified/conflicted files are
  fingerprinted (HEAD only for Soft) before confirmation. A hard reset is
  refused when the target tracks an untracked or ignored worktree path
  (including file/directory swaps and `core.ignorecase` matches), with the
  notice `these untracked files would be overwritten: … — move them first`
  (listing up to 5 paths). On success the notice reads `Reset <branch> to
  <short> (was <previous short> — find it in the reflog · open Reflog with
  g in Commit Graph)` and all views refresh; if HEAD, the work tree, or the index changed while the dialog
  was open the write aborts with `HEAD changed, confirm again` or `Working
  tree changed — confirm again`. Refused while an operation is in
  progress, on an unborn HEAD, or when the target is not a commit.

### Stash Detail

Read-only detail for one stash entry: message, branch it was made on,
time, base commit, and the file list split into `Staged` (`stash^1` to
`stash^2`), `Unstaged` (`stash^2` to `stash`), and `Untracked` (empty tree
to `stash^3`, when present). Selecting a file shows its diff preview from
the matching revision pair; `Open diff` opens the read-only File Diff view.

Actions: **Apply**, **Pop**, **Drop…**, **Branch…**, **Open diff**, **Back**.

- **Apply** offers `Apply` or `Apply and restore staged state too
  (--index)`. The stash is kept; conflicts leave no in-progress state
  file, so the workspace reports a red notice naming the unmerged paths and
  the Changes view shows the Conflicted group. Apply and Pop refuse while
  unresolved conflicts already exist (`resolve existing conflicts first`)
  and before writing when the work tree is dirty on a path the stash touches
  (`local changes would be overwritten` / `already exists`); if git still
  fails after partially writing, the notice reports what it restored or
  modified before refusing.
- **Pop** confirms, applies, and drops the stash only when the apply is
  clean. A conflicting pop keeps the stash and says so in the red notice.
- **Drop…** is a danger confirmation (Cancel first) naming the message,
  file count, and stash commit SHA, with `git stash store -m "<message>"
  <sha>` to restore the entry and `git stash apply <sha>` to apply the
  changes until git garbage-collects it. The entry is verified from one
  `stash list` snapshot under the lock immediately before dropping; if the
  list shifted since confirmation the drop is refused with `confirm again`.
  The dropped SHA is read from git's output (and the before/after
  difference); if a racing stash made the drop remove a different entry, it
  is restored with `git stash store` and the notice says nothing was lost.
- **Branch…** asks for a branch name (validated like branch creation),
  confirms, and runs `git switch -c <name> <stash^1>`, `git stash apply
  --index <sha>`, then the verified drop; the stash is kept when the apply
  conflicts or fails.

Entry points: Tab3 STASHES rows (click for Stash Detail; native menu Apply,
Pop, Drop…, Branch…), the Stash Detail action links, and the Changes
header `Stash…`.

### Compare

Lists the file changes for `<commit>..HEAD` or `<commit>..working tree` with
a diff preview. `Enter` or `Open diff` opens the selected file in the
read-only File Diff view; `b` goes back.

### Session Changes

Read-only compare of one transcript-attributed session's first commit
parent against that worktree's working tree, using the same file list and
diff preview components as Compare. The header reads
`Session Changes · <agent> · <short session> · <short base>..HEAD`; a root
commit diffs against git's empty tree and says `from the first commit`.
The base is the parent of the chronologically earliest commit attributed to
that session in that worktree (ordered by transcript line ordinal, not
SHA); when the session has no attributed commit yet the body says
`no tracked commits for this session`. `Enter` / `Open diff` opens the
selected file in the read-only File Diff view; `b` / `Back` returns.

Entry points: clicking the agent badge or Agent line in Commit Graph /
Commit Detail, `Open agent session…` in the Worktrees view, and the palette
action `explorer_git_session_changes` ("Git: Session Changes").

### File History

`git log --follow` for one file, paged 200 commits at a time. Each row shows
the change kind, subject, rename/copy marker `old → new`, author, relative
time, and short SHA (narrow panes drop the author/age columns first). The
selected commit shows that commit's diff for the file using the path as it
was at that commit (renames followed; root/add uses an empty old side; merges
diff against the first parent).

Actions: **Open commit** (Commit Detail), **View file at this revision**
(capped read-only blob viewer, 64 KiB), **Blame at this revision**, **Back**.
Entry points: `History` in the File Diff header, `History` in Commit Detail
for the selected changed file, and `h` on a Changes row (or in File Diff).

### Branch Compare

Compares two refs with three separately labelled results: reachability
(`↑ahead ↓behind` plus paged `Only in <target>` / `Only in <base>` commit
lists), the merge-base diff (`base...target`), and the direct tip-vs-tip diff.
The header shows `base ← target` with a `swap` link and the counts; tabs are
`Changes (merge base)` · `Changes (direct)` · `Commits`. File rows open File
Diff with the matching revision pair; commit rows open Commit Detail. When
the histories have no merge base the view says so and shows only the direct
diff.

Entry points: `Compare with current…` in the Tab3 BRANCHES row menu, `Compare…`
in the Commit Graph header (native picker of local branches), and right-click
on a Commit Graph ref chip (`Compare with HEAD`).

### Blame

Line-by-line attribution with a separate left gutter: short SHA, author
(palette color), and age appear only on the first line of each run; code keeps
its syntax highlighting. Uncommitted working-tree lines show `Not committed`.
The chosen flags are `--porcelain` only (no `-M`/`-C`/`-w`), so lines moved
within a file belong to the commit that moved them. Files over the 64 KiB
viewer cap and binary files are refused with a reason; the command has a 10 s
budget.

Clicking a gutter run opens Commit Detail; `p` blames the parent revision
(`previous` path) of the selected line's commit; `Enter` opens that commit's
File Diff for this file (uncommitted lines open the working-tree diff).
Actions: **Open diff**, **Blame parent**, **Open commit**, **Back**. Entry
points: `Blame` in the File Diff header, `Blame at this revision` in File
History, and `Blame` in Commit Detail.

### Branch actions

Branch-management writes run in the workspace pane through `GitWriter` and
the per-repository lock; the sidebar menus only route an action to the pane.

- **New branch**: name input, validated with `git check-ref-format --branch`
  and refused when the local name already exists; then a picker offers
  `Create` or `Create and check out` (the latter reuses the safe `git switch`
  checkout). Sources are a branch (`New branch from here…`), a remote branch
  (created with `--track`, setting the upstream), or a commit (`New branch
  here…` in Commit Graph / Commit Detail).
- **Rename**: name input prefilled with the current name (`git branch -m`,
  never `-M`); the new name must be valid and not already exist. Renaming
  the current branch is allowed; git moves upstream configuration with it.
- **Delete**: refused for the current branch and for any branch checked out
  in a worktree (the dialog names the worktree). A branch merged into its
  upstream or HEAD asks for a normal confirmation. An unmerged branch shows a
  danger confirmation (Cancel first) listing the tip SHA, the count and up to
  three subjects of commits that become unreachable from any ref, and noting
  that they will be unreachable and can be recovered with
  `git branch <name> <tip>` until git garbage-collects them. Under the lock
  the merged state and tip are re-checked; every delete is a compare-and-swap
  (`git update-ref -d refs/heads/<branch> <expected tip>`) so a moved tip
  aborts with `confirm again`, then the branch config section is removed.
  Remote branch deletion is not offered.
- **Set / unset upstream**: picker of remote-tracking branches
  (`git branch --set-upstream-to=<remote>/<branch> <branch>`), with
  `Unset upstream` when the branch already tracks one
  (`git branch --unset-upstream <branch>`). Available from the Tab3 branch
  menu and, when the current branch has none, from the Changes header.
- **Merge into current**: picker offering `Merge (fast-forward if possible)`,
  `Merge commit (--no-ff)`, and `Fast-forward only (--ff-only)`
  (`git merge --no-edit …`). Refused during an in-progress operation; a
  dirty tree is refused by git with its overwritten-file list shown. Hooks
  run. Conflicts land in the in-progress banner (Continue / Abort).
- **Rebase current onto**: non-interactive `git rebase <upstream>`
  (`GIT_SEQUENCE_EDITOR=true`, never `-i`); the user's `rebase.rebaseMerges`,
  `rebase.updateRefs`, and `rebase.autoStash` configuration applies as-is.
  When the rebase would rewrite commits already reachable from a
  remote-tracking ref, a danger confirmation explains that a force push
  would be needed and that rex-explorer will not push for you. Conflicts
  land in the in-progress banner; an autostash conflict after a completed
  rebase is reported like Pull's autostash notice. Refused during an
  in-progress operation.

### Worktrees

Lists every worktree (current marked, branch or detached short SHA, path,
dirty count, upstream arrows, locked/prunable tags). When a row's path
equals a live observed panes worktree_path exactly one pane, the row shows
a dim `agent · status` suffix after the branch and offers
`Open agent session…` (`a`).

| Key / action | Effect |
|---|---|
| `Enter` / `Switch` | Switch the workspace to that worktree (Changes view) |
| `a` / `Open agent session…` | Open Session Changes for that worktree's live agent session (only when exactly one pane is linked) |
| `t` / `Open in new tab` | `rex window new` in the same session |
| `n` / `New worktree…` | Branch input → path input (prefilled `<repo-parent>/<repo-name>-<branch-slug>`, `~` expanded) → confirmation; creates a new branch worktree, then switches to it and offers `Open in new tab (t)` |
| `d` / `Remove…` | Danger confirmation (names ignored entries when present); keeps the branch; never `--force` |
| `p` / `Prune` | Confirmation for stale entries; runs `git worktree prune` |

Removal refuses the main, current, locked, prunable, missing, or dirty
worktree, and refuses when a session terminal is inside the target path.
The ignored-entry snapshot shown in the dialog is re-checked at write time;
if it changed, removal aborts and asks for a new confirmation.

### In-progress operations

When the worktree's git dir holds in-progress state, the workspace shows a
banner above the view:

- `Revert`, `Cherry-pick`, `Merge`, or `Rebase` in progress with the
  conflict count.
- **Continue** is enabled only when there are no conflicted paths; it asks
  for confirmation.
- **Skip** appears for an empty cherry-pick or revert (already applied),
  without a confirmation dialog.
- **Abort** is a danger confirmation (Cancel listed first).
- `am`, `bisect`, and stale rebase state show a terminal hint instead of
  Continue/Abort.

Resolving the last conflicted path shows `all conflicts resolved — Continue
is available`; the banner's Continue link unlocks on the next status
refresh.

Revert, cherry-pick, checkout, amend, reset, merge, rebase, and sync refuse
to start while any operation is in progress.

## Keys and mouse

Global workspace keys (pane focused):

| Key | Action |
|---|---|
| Up / `k`, Down / `j`, PageUp, PageDown | Move selection / scroll |
| `Enter` | Open the selected item (diff, details, switch worktree) |
| `b` or Backspace | Back along the navigation stack (capped at 50) |
| `r` | Refresh |
| `q` or `Esc` | Close the layer |
| `↑` / `↓` in File Diff | Move the line cursor over changed lines |
| `space` / `a` in File Diff | Toggle the cursor line / select the current hunk |
| `Esc` in File Diff | Clear the line selection when non-empty, otherwise close |
| `o` / `O` | On a conflicted row: keep the ours / theirs side (one-sided conflicts keep the file or delete it according to which side is missing) |
| `a` on a conflicted row | Mark resolved (still selects the current hunk in non-conflicted File Diff views) |
| `e` on a conflicted row | Open in `$VISUAL` / `$EDITOR`, or open the working file in the read-only viewer split |
| `m` on a conflicted row | Full conflict menu (keep sides/file, delete, mark resolved, open in editor) |
| `m` on an untracked row | Ignore menu: Add to .gitignore… / Add to local exclude… → This file / All `*.ext` |
| `s` | Stage (Changes/File Diff): in File Diff, selected lines or the hunk under the cursor when patchable; whole-file link otherwise |
| `u` | Unstage (Changes/File Diff), same hunk/selection rule |
| `c` | Commit… (Changes) |
| `d` | Discard… (Changes/File Diff, unstaged only; danger confirm lists lost lines for hunk/line selections) or Remove… (Worktrees) |
| `x` | Reset current branch to here… (Commit Graph and Commit Detail) |
| `y` | Copy SHA (Commit Graph, Commit Detail, and Reflog) |
| `f` | Filter commit graph (Author / Path / Since / Until / Contains text / Clear all) |
| `/` | Find commit (Commit Graph) |
| `n` | Next match (Commit Graph) or New worktree… (Worktrees) |
| `g` | Open Reflog (Commit Graph) |
| `t` | Open in new tab (Worktrees) |
| `h` | File History for the selected file (Changes) or current file (File Diff) |
| `v` | View file at this revision (File History) |
| `p` | Blame the parent revision of the selected line (Blame) or Prune (Worktrees) |

Mouse: left-click selects rows and activates links/actions; in Blame,
clicking the gutter opens Commit Detail; right-click on a Commit Graph
commit row or Commit Detail view opens the commit row menu (on a branch
ref chip it opens Branch Compare with HEAD; on a tag chip it opens the tag
menu; left-clicking a tag chip also opens the tag menu); `m` opens the same
commit row menu on Commit Graph and Commit Detail; right-click on a Reflog
row opens its row menu; right-click on a conflicted
row opens the conflict menu; right-click on an untracked Changes row opens the
ignore menu; the wheel and
PageUp/PageDown scroll three rows per notch
(selection changes only on click or keys); dragging the title row moves the
layer; title controls minimize, maximize/restore, and close.

## Actions and safety

| Action | Behavior | Safety |
|---|---|---|
| Stage / Unstage | Runs immediately; notice reports the result | Per-repository lock; path-validated arguments; unborn HEAD unstages with `rm --cached` |
| Stage / Unstage hunk or lines | Minimal patch for the selected `+`/`-` lines (`git add -p` edit rule) applied on stdin with `git apply --cached` / `--cached --reverse --recount`; notice reports the line count | Stale-diff hash re-checked under the lock (`file changed, refresh and try again`); `--check` first; no temp file; whole-file only for binary/mode/rename/submodule/conflicted/untracked/over-cap |
| Discard hunk or lines | Danger confirmation lists the selected changed lines that will be lost; applies `git apply --reverse --recount` on stdin | Cancel first; stale-diff hash guard; `--check` first; never touches untracked files |
| Discard | Confirmation names the file count, detail says untracked files are not affected | `restore --worktree` on tracked paths only; untracked/unknown paths refused; `git clean` never called |
| Keep ours / Keep theirs / Keep file / Delete file / Mark resolved | Kind-specific buttons, `o`/`O`/`a`, or the `m`/right-click menu; `Keep …` confirms manual edits are lost, `Delete file` is a danger confirmation, `Mark resolved` warns while markers remain | Under the repository lock; HEAD and unmerged-index fingerprint captured at dialog open are re-checked (`HEAD changed, confirm again` / `conflicts changed, refresh and try again`); `checkout --ours\|--theirs -- <path>`, `add -- <path>`, `rm -- <path>`; paths after `--`; never `--force` or `git clean` |
| Open in editor | `$VISUAL` then `$EDITOR` (whitespace split, no shell; first word must resolve on PATH) launched in a Rex split beside the workspace with the absolute path and cwd = worktree root | Working-tree file opens in the read-only viewer split with `no usable $VISUAL/$EDITOR` when no usable editor is set; missing file shows a notice only |
| Commit | Message input (empty message does nothing) → confirmation naming staged count and subject; hooks run | `commit --cleanup=whitespace -F -`; nothing staged fails before writing |
| Amend | Message input prefilled with HEAD's full message → confirmation naming the commit, staged files, and detached warning | `commit --amend --no-reset-author --cleanup=whitespace -F -`; hidden for unborn/merge/in-progress; disabled when pushed/tagged; re-checks HEAD, staged set, detached state, publish state and in-progress under the lock |
| Reset | Soft / Mixed / Hard picker → confirmation naming the branch (or detached HEAD), target short SHA and subject, and commits leaving the branch; Hard is a danger confirmation listing unique files lost (staged/unstaged breakdown), conflicted file count, submodule changes (recorded commits reset, submodule work trees untouched), and keeping untracked files; success notice names the previous HEAD and the reflog | Preview recomputed after the mode pick (overwrite check only for Hard); HEAD/status/index/work-tree-hash fingerprint (HEAD only for Soft) re-checked under the lock (`HEAD changed, confirm again` / `Working tree changed — confirm again`); refused while an operation is in progress, on an unborn HEAD, when the target is not a commit, when a hard reset would overwrite untracked/ignored files tracked by the target, including directory/file swaps and `core.ignorecase` matches (`these untracked files would be overwritten: … — move them first`), or when HEAD moved since the dialog opened; runs `git -c submodule.recurse=false reset --soft\|--mixed\|--hard <full-sha> --`; never `--force`/`--merge`/`--keep` and never `git clean` |
| Revert / Cherry-pick | Confirmation naming subject and short SHA; a merge commit first asks for the mainline parent (`explorer_git_pick`) | `--no-edit`; refused while another operation is in progress or a dialog is open |
| Checkout branch / detached | Confirmation naming the branch/branch tip or commit; detached checkout is a danger confirmation | Never forces or discards changes; git's refusal message and overwritten-file list are shown; refused while an operation is in progress |
| Create / Rename branch | Name input + `Create` / `Create and check out` picker, or rename input | `check-ref-format --branch`; existing local names refused; remote-branch creation uses `--track`; rename uses `branch -m`, never `-M` |
| Create tag | Name input (`Create tag at <short> <subject>`) → optional message input (empty = lightweight; non-empty = annotated, `--cleanup=verbatim -F -` on stdin) → notice | `git check-ref-format refs/tags/<name>`; empty/leading `-`/`@{`/existing tags refused; never `-f`; `#` lines kept; lightweight create refused when `tag.gpgSign=true` (`tag.gpgSign is on: enter a message to create a signed annotated tag`); `GPG_TTY` unset and non-interactive so a signing passphrase prompt fails instead of hanging |
| Push tag | Tag menu `Push tag to <remote>…` → remote picker only when several remotes (branch upstream remote, else `origin`, listed first) → progress + clickable Cancel | `push --no-follow-tags <remote> refs/tags/<name>:refs/tags/<name>` through the 120 s non-interactive network path; never `--force`, `+`, `--tags`, or `--follow-tags`, and `--no-follow-tags` overrides `push.followTags=true`; mirror remotes refused; git's rejection message shown with credentials stripped |
| Delete local tag | Danger confirmation naming the commit subject and short SHA; states remote copies are not deleted | Raw `refs/tags/<name>` object id read when the confirm opens, re-checked under the repository lock (`confirm again` on change, including a re-annotated tag at the same commit), then deleted atomically with `update-ref -d refs/tags/<name> <old-oid>`; never deletes remote tags |
| Delete branch | Merged: normal confirmation → `branch -d`; unmerged: danger confirmation naming unreachable commits and tip → `branch -D` | Current branch and branches checked out in any worktree refused; merged state and tip re-checked under the lock (`confirm again` on change); remote deletion out of scope |
| Set / Unset upstream | Picker of remote branches; `Unset upstream` when one is configured | Sets/unsets `branch.<name>.remote`/`merge` via `branch --set-upstream-to` / `--unset-upstream` |
| Merge into current | Strategy picker (`ff if possible` / `--no-ff` / `--ff-only`) | `merge --no-edit`; refused during in-progress operations; dirty-tree refusal shown with git's file list; conflicts use the banner; hooks run |
| Rebase current onto | Non-interactive `rebase <upstream>`; danger confirmation when it would rewrite pushed commits | `GIT_SEQUENCE_EDITOR=true`, never `-i`; re-checks pushed state under the lock; never pushes; conflicts use the banner; autostash conflict reported like Pull |
| Create stash | Picker (tracked / including untracked / staged only, version-gated) + optional message → `stash push [-u\|--staged] -m <msg>` | Never `-a`; refuses nothing to stash and in-progress operations; `--staged` hidden below git 2.35 |
| Apply / Pop stash | Apply picker (`--index` choice) or Pop confirm → `stash apply [--index] <sha>`; pop drops only on a clean apply | Verified `(index, sha)` before writing; applies by SHA so a shifted index cannot apply the wrong stash; refused in-progress, while conflicts already exist, and when dirty paths collide with stash paths; partial writes reported before refusing; conflicts report unmerged paths in a red notice and keep the stash |
| Drop stash | Danger confirmation (Cancel first) names message, file count, and stash SHA with `git stash store -m "<message>" <sha>` and `git stash apply <sha>` recovery → `stash drop stash@{n}` | Verified from one `stash list` snapshot before; dropped SHA checked against the confirmed one; a wrong drop is restored with `git stash store` and reported (`nothing was lost, confirm again`) |
| Branch from stash | Name input validated like branch create, then confirmation → `switch -c <name> <stash^1>`, `stash apply --index <sha>`, verified drop | `check-ref-format --branch` and existing local names refused; verified `(index, sha)`; refused in-progress; conflicts keep the stash and report |
| Continue / Skip / Abort | Continue asks confirmation (only with no conflicts); Skip runs for an empty cherry-pick/revert; Abort is a danger confirmation | `GIT_EDITOR=true` keeps revert/cherry-pick from opening an editor |
| New / Remove / Prune worktree | Dialog chains described above | Removal validates clean/non-main/non-current/unlocked and terminal usage; never `--force`; ignored-entry snapshot checked at write time |
| Add to .gitignore / local exclude | Pickers choose `.gitignore` or local exclude, then `This file` / `This folder` / `All *.ext`; notice names the escaped pattern and warns about still-tracked matches | Under the repository lock; append-only atomic temp+rename keeps other lines, existing mode and CRLF/LF; a new file gets `0666 & !umask`; duplicate exact line returns already-present; symlink/non-regular target refused; literal wildcard/`#`/`!`/trailing-space escaping; tracked-path lookup treats names literally and a lookup failure after the write still reports success with no warning; never runs `git rm --cached` |
| Fetch / Pull / Push | See [Sync and authentication](#sync-and-authentication) | Never forces; non-interactive; credentials stripped |

Every Git write is serialized through one `GitWriter` thread and a
per-repository `flock` keyed by the **common git dir**, so two worktrees of
one repository serialize against each other and against other
rex-explorer windows (a held lock reports that another window is writing).
A dialog is open for at most one action at a time; a second request while
one is open shows a footer notice. Dialog calls time out after 5 minutes
(process group killed) and a timeout, failure, cancel, Esc, or unparsable
answer is treated as "no".

No Git command constructed by the workspace passes `--force`,
`--force-with-lease`, or a `+refspec`; pull rebase uses only `--rebase` or
`--rebase=merges`; standalone rebase is never `-i`; delete paths are guarded,
`-D` is only used for a confirmed unmerged branch, and `git clean` is never
called.

## Sync and authentication

`Fetch`, `Pull`, `Push`, and `Fetch all` appear in the Changes and Commit
Graph headers; Tab3 routes the same actions to the pane.

- **Fetch** prunes remote-tracking refs (`fetch --prune --no-prune-tags`).
  It resolves the branch's configured remote; if there is none it picks
  among remotes or offers `Fetch all remotes`. `Fetch all` runs
  `fetch --prune --no-prune-tags --all`.
- **Pull** is fast-forward only by default (`--no-rebase --ff-only`). A
  diverged branch reports `Branch has diverged: N ahead, M behind` and
  opens a picker: `Pull with rebase` / `Pull with merge`, ordered by the
  user's `pull.rebase` but always shown. Conflicts leave the in-progress
  banner (Continue/Abort). Detached HEAD and unborn branches disable Pull.
- **Push** never forces. Without an upstream it asks to push and set
  upstream (`-u`), choosing the remote when several exist. When the branch
  tracks a differently named branch, a picker offers pushing to a new
  same-named branch or into the upstream. A rejected non-fast-forward push
  reports git's error and does not retry or force.

Network jobs run with a 120 s timeout; the footer shows
`fetching…`/`pulling…`/`pushing…` with a clickable **Cancel** that kills the
process group. They run non-interactively:

- `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, and a failing
  `GIT_ASKPASS` (with `SSH_ASKPASS` removed);
- `-o BatchMode=yes` appended to the user's `GIT_SSH_COMMAND` (or
  `ssh -o BatchMode=yes` when unset);
- credentials embedded in remote URLs (userinfo in `scheme://…`) are
  stripped from stderr, notices, timeout arguments, and JSON;
- authentication failures do not prompt in the pane: the notice tells you
  to fetch in a terminal (for example after re-authenticating), and
  nothing waits for input.

Some configurations are deliberately refused with a message telling you to
use a terminal:

- legacy remotes defined by `.git/remotes/<remote>` or
  `.git/branches/<remote>` (their refspecs are invisible to
  `remote.<name>.fetch`);
- a fetch refspec that writes anywhere outside `refs/remotes/` (fetching
  could rewrite or prune local branches);
- `fetch.pruneTags` / `remote.<name>.pruneTags` on a pull (pull would prune
  local-only tags);
- `remote.<name>.mirror=true` on push (a mirror push cannot be combined
  with a single-branch push).

Pull and push also refuse detached HEAD and any in-progress operation.

## CLI

Read-only Git queries (any path inside the work tree for `--repo`):

```sh
rex-explorer git status --repo <path> [--format json]
rex-explorer git log --repo <path> [--limit N] [--skip N] [--all] [--format json]
rex-explorer git show --repo <path> --sha <oid> [--format json]
rex-explorer git refs --repo <path> [--format json]
rex-explorer git worktrees --repo <path> [--format json]
```

The JSON shapes are in [cli-json.md](cli-json.md).

Open or reuse the floating workspace layer (always prints JSON with
`layer_id`, `block_id`, `created`):

```sh
rex-explorer git-workspace-open --session <id> --repo <path> [--view changes|file-diff|graph|reflog|commit|worktrees|checkout|session-changes] [--sha <oid>] [--file <path>] [--side staged|unstaged] [--worktree <path>] [--worktree-action remove|new] [--branch <name>] [--block <block-id>]
```

`--view file-diff` requires `--file`; `--view commit` requires `--sha`;
`--view checkout` requires `--branch` and routes a branch-checkout
confirmation; `--view session-changes` requires `--block`; `--worktree-action`
requires `--view worktrees`, with `remove` requiring `--worktree` (an
absolute path) and `new` taking no `--worktree`. There is no CLI write
surface for Git.

Agent-aware Git commands:

```sh
rex-explorer agent sync
rex-explorer agent panes [--format json]
rex-explorer agent commits --repo <path> [--format json]
rex-explorer agent attribution --repo <path> <sha> [--format json]
```

## Agent-aware Git

Attribution comes exclusively from the agent's own transcript outside the
repository. **No hook is installed, nothing is written into the user's
repository, and no commit author or email is ever used.**

- **Transcript witness**: a coding agent prints git's own commit result
  (`[<branch> <7-40 hex>] subject`, including `(root-commit)` and
  `[detached HEAD <sha>]`) into its transcript. The scanner reads only the
  transcript files the history scan already touches (Claude Code, omp,
  Codex, droid), newest-modified first, and only files modified within the
  last 90 days. One scan call has a 256 MiB global read budget and reads at
  most 4 MiB per file per pass; offsets persist in `agent_meta` (and in
  memory for the panel writer), so repeated calls resume until caught up.
  Lines without `] ` or JSON-encoded `[` are skipped by a byte prefilter
  before JSON parsing, lines over 1 MiB are never parsed, and malformed
  lines are skipped. Only tool-result output is scanned as a witness,
  through an explicit per-agent extractor over each agent's tool-output
  JSON shapes; prose, reasoning, and tool inputs (including files written or
  edited) are never witnesses. Each witness records `(agent, session_id, cwd, sha,
  branch, line_ordinal)`; the abbreviated sha and cwd are resolved with
  bounded git commands, and the resolved oid must start with the witnessed
  text (a ref named like a short sha cannot steal it).
- **Pane link**: the live pane records its transcript `session_id` next to
  the existing `history_agent` and `cwd`. The `(agent, cwd)` lookup walks
  only that agent kind's root (agents without a transcript source walk
  nothing) and is cached in `SessionRefresh` with a 120 s TTL and 256
  entries. A transcript whose session id tail matches the block's own id
  wins over the newest session for `(agent, cwd)`; when several panes still
  map to one session, only one claims it and the rest get none. A witness
  attributes only when exactly one pane matches the same agent, session id,
  and worktree; two live panes for one session attribute to neither.
  Closed panes keep their attribution and show as not live. Stored
  witnesses are first-witness-wins, and reusing a pane block for a new
  session clears its old-session commit links.
- **Squash aliases**: because PRs squash-merge, a branch commit sha
  witnessed in a transcript may never land on `main`. A bounded
  reconciliation pass (background writer only) maps each unmatched
  witnessed sha to the reachable commit with the same `git patch-id
  --stable` result, requiring exactly one reachable and one witnessed
  commit per patch-id; ambiguous or multi-commit squashes are never
  guessed. The alias row is keyed by the reachable sha, copies the
  witness's agent, session, cwd, branch, and timestamps, and records the
  witnessed sha in `alias_of`; a real witness for the reachable sha
  replaces it. The commit badge then renders from the reachable sha, so
  squashed commits keep their agent attribution. Repositories are
  reconciled in ascending unmatched-row order with their own budget slice
  (remaining time divided by remaining repositories, 1 s floor), and
  in-flight progress (head, rev-list index, matched targets, processed
  witness patch ids) persists under `reconcile_progress:<repo_root>` so an
  expensive repository resumes on later sync calls instead of starving
  smaller ones.
- **Writer**: the panel leader's poll path (never the render thread) scans
  and writes witnesses and panes in its own background thread. Only the
  **panel leader** records panes, so a second panel in the same session
  stays a reader and records nothing; `agent panes` can be empty while a
  panel runs elsewhere. Writes are
  skipped when the witness+pane fingerprint is unchanged; in-memory
  witnesses are capped at 5,000; pruning runs at most hourly (commits older
  than 90 days, closed panes older than 7 days, commits capped at the
  newest 5,000). Errors are logged and swallowed.
- **Repository identity**: rows are keyed by the repository's common git
  dir (`locate_worktree(...).common_dir`), not the worktree root. Two
  clones with the same sha never share badges; linked worktrees share their
  repository's rows. Worktree lookup keys and lookups are canonicalized.
- **Workspace reads**: the workspace process reads the database only in its
  existing worker/refresh path, cached with a 2 s TTL keyed by
  `(repo_root, generation)`. A missing or unreadable database degrades to
  no badges, never an error banner; open/query failures are logged once per
  process at warn. The palette/CLI block id for Session Changes is cleared
  when the view is left.

## Agent-facing UI actions

The workspace and sidebar call registered Lua dialog actions; they are
UI-only and not intended for the palette (Rex has no hidden-action flag, so
their palette titles are explicit):

- `explorer_git_confirm` ("Git: Confirm") — `title`, optional `detail`,
  `confirm`, optional `danger`; danger dialogs list Cancel first.
- `explorer_git_input` ("Git: Input") — `title`, optional `placeholder`,
  optional `value`.
- `explorer_git_pick` ("Git: Pick") — `title`, optional `detail`, and
  `options` as a JSON list of `{ id, title }`.
- `explorer_pick` ("Sidebar: Pick") — generic picker for Tab1/Tab3 native
  menus.
- `explorer_git_session_changes` ("Git: Session Changes") — opens the Git
  workspace on the focused pane's agent session changes (`--view
  session-changes --block <block>`).

All return cancellation/errors as data (`{ confirmed = false, why = … }`,
`{ text = nil, why = … }`, `{ id = nil, why = … }`); a Rex UI error escapes
as a Lua error and the Rust caller treats the failed call as "no".

## Known limitations

- **Dialogs are centered in the Rex window**, not anchored to the clicked
  row; one dialog at a time, and a dialog left unanswered for 5 minutes is
  treated as cancel.
- **Amend's "pushed" check is local**: it reads `branch -r --contains HEAD`,
  the configured upstream, and tags pointing at HEAD. A commit pushed from
  another clone is invisible until you Fetch; remote tags are not tracked
  locally, so any local tag prevents amending. Amending re-checks under the
  lock, but a commit created in a terminal in the millisecond between that
  check and the amend is amended (it stays in the reflog).
- **Branch deletion accepts local branches only**; deleting remote branches
  is out of scope. The rebase "pushed commits" warning also reads local
  remote-tracking refs, so Fetch first when unsure.
- **Legacy/unsafe remote configurations are refused** (see the list under
  [Sync and authentication](#sync-and-authentication)); use a terminal.
- **Single-worktree repositories start with `WORKTREES` folded**: the
  section and the Changes header `Worktrees` link stay available so the
  first worktree can be created from `+ New worktree…`.
- **Worktree removal** refuses dirty, untracked, locked, prunable, missing,
  main, current worktrees and worktrees containing a session terminal's cwd;
  it never forces. It snapshots ignored entries for the confirmation and
  asks again if they changed before the write.
- **Status freshness**: work-tree status refreshes on a bounded 5 s timer
  and on focus return, so the dirty marker and Change counts can lag a
  quick external edit by up to 5 s.
- **Submodule status is read-only**: Tab3 `SUBMODULES` and the Changes
  gitlink marker never run `git submodule update/init/sync/foreach` and
  never fetch; nested submodules are listed only under an initialized parent
  (depth 3, 200 entries, shared 5 s budget), and rows left unprobed when the
  budget expires read `not checked`.
- **Hunk/line staging is strict about stale diffs**: a hunk or line action
  aborts with `file changed, refresh and try again` if the file's diff
  differs from what was rendered. Whole-file-only reasons (binary,
  mode-only, rename/copy, submodule, conflicted, untracked, diff over
  4 MiB) are shown next to the actions instead of hunk links.
- **No forward navigation**: Back restores selection and scroll from a
  stack capped at 50; there is no Back-forward pair.
- **Branch pickers are local unless stated**: Merge into current and Rebase
  current onto use a branch row chosen in Tab3; New branch from here on a
  remote branch creates a tracking local branch.
- **New worktree creates a new branch** through the UI flow (branch → path
  → confirm); existing-branch/detached worktree creation is not offered in
  the workspace.
- **Graph search and paging are capped** at 2,000 loaded commits (200 per
  page); the footer reports `end of history` or `shallow history` at the
  boundary. Graph filters query Git server-side (`--author`, `--since`,
  `--until`, `-S`, and `-- <paths>`) with literal matching and validated
  dates; filtered pages use a 20 s timeout, are cancellable while showing
  `Searching…`, and path filters use Git's default history simplification
  (the title says `filtered view`). The signature check never fails the
  view: missing or failing gpg/ssh shows `signature: unavailable`.
- **Blame flags are exact attribution**: `--porcelain` only, without
  `-M`/`-C`/`-w`. Lines moved within a file are attributed to the move commit
  and whitespace-only edits are attributed normally. Blame refuses binary
  files and files over 64 KiB, and runs with a 10 s timeout.
- **File History merge commits** are diffed against their first parent; with
  `--follow`, history follows a single path through renames and copies.
- **Branch Compare has no merge base** for unrelated histories: the view
  reports that and shows only the direct diff. Commit lists load 200 per
  page as you scroll the Commits tab.
- **Reflog is read-only and paged**: only `HEAD` and `refs/heads/*` are
  allowed (`refs/stash` belongs to Stash Detail); 200 entries load per page,
  and `git log -g` is not used because it skips pruned entries — the reflog
  file is read directly and object presence checked with `cat-file`.
- **Stash creation never includes ignored files**: `-a` is not offered;
  `Stash staged only` is hidden when the repository's git is older than
  2.35. Stash detail addresses the entry by `(stash@{n}, sha)`; if the
  stash list shifts under it, the view reports `stash list changed — back`.
- **Stash conflicts have no in-progress state file**: an apply/pop
  conflict shows a red notice and the Changes Conflicted group instead of
  the Continue/Abort banner, and the stash is kept. Git has no
  compare-and-swap for `stash drop`; the index is verified from one
  `stash list` snapshot immediately before dropping and the dropped SHA is
  checked against the confirmed one, restoring a wrongly dropped entry with
  `git stash store` so a concurrent stash is never lost.
