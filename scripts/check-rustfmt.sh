#!/bin/sh
# Check rustfmt on touched Rust files only. The repository has legacy
# unformatted files; formatting is enforced incrementally so a commit never
# requires reformatting untouched modules.
#
# "Touched" is the union of uncommitted changes (staged, unstaged, untracked)
# and files changed on the current branch vs the merge base with origin/main
# (falling back to local main). This keeps `make check` honest after a commit
# and matches CI, which checks the whole tree. Deleted files are skipped.
set -eu

list=$(mktemp "${TMPDIR:-/tmp}/rex-explorer-rustfmt.XXXXXX")
filtered="$list.filtered"
trap 'rm -f "$list" "$filtered"' EXIT

# Uncommitted tracked changes (staged + unstaged vs HEAD).
if git rev-parse --verify -q HEAD >/dev/null 2>&1; then
  git diff --name-only --diff-filter=ACMRT -z HEAD -- >>"$list"
else
  git ls-files -z --cached >>"$list"
fi
# Untracked files (not deleted).
git ls-files -z --others --exclude-standard >>"$list"

# Committed changes on this branch since it diverged from main.
base=
if git rev-parse --verify -q refs/remotes/origin/main >/dev/null 2>&1; then
  base=refs/remotes/origin/main
elif git rev-parse --verify -q refs/heads/main >/dev/null 2>&1; then
  base=refs/heads/main
fi
if [ -n "$base" ]; then
  merge_base=$(git merge-base HEAD "$base" 2>/dev/null || true)
  if [ -n "$merge_base" ]; then
    git diff --name-only --diff-filter=ACMRT -z "$merge_base" HEAD -- >>"$list"
  fi
fi

# Keep existing .rs files only; paths are NUL-separated and deduplicated so
# spaces and other special characters pass through untouched.
xargs -0 -n 64 sh -c '
  for f do
    case "$f" in
      *.rs) [ ! -f "$f" ] || printf "%s\0" "$f" ;;
    esac
  done
' sh <"$list" >"$filtered"

if [ -s "$filtered" ]; then
  sort -zu "$filtered" -o "$filtered"
  xargs -0 rustfmt --edition 2024 --check <"$filtered"
fi
