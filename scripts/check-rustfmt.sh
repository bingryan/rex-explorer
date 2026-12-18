#!/bin/sh
# Check rustfmt on touched Rust files only. The repository has legacy
# unformatted files; formatting is enforced incrementally so a commit never
# requires reformatting untouched modules.
set -eu
files=$(git status --porcelain | awk '$NF ~ /\.rs$/ && $1 != "D" {print $NF}')
if [ -z "$files" ]; then
  exit 0
fi
echo "$files" | xargs rustfmt --edition 2024 --check
