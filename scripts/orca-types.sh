#!/usr/bin/env bash
# Regenerate the Orca plugin typings and keep them tracked in git.
# `orca plugin types` writes `.orca/.gitignore` containing `*`, which would
# silently ignore new type modules on the next regenerate. Replace it with the
# only directory we actually ignore (`shots/`), then force-add `.orca`.
set -euo pipefail

repo_root=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo_root"

orca plugin types .
printf 'shots/\n' > .orca/.gitignore
git add -f .orca
printf 'Orca types regenerated and staged; review and commit the .orca changes.\n'
