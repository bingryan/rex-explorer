#!/bin/sh
# One-line installer for rex-explorer.
#
# Downloads the matching prebuilt release tarball from GitHub, verifies it
# against the published SHA256SUMS, unpacks it under
# ~/.local/share/rex-explorer/<version>/, and symlinks the binaries into
# ~/.local/bin (created if missing). Re-running with a newer release upgrades;
# the previous version directory stays for rollback.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/bingryan/rex-explorer/main/scripts/install.sh | sh
#
# Override the destination with REX_EXPLORER_BIN_DIR (default ~/.local/bin)
# and the data root with REX_EXPLORER_DATA_DIR (default ~/.local/share/rex-explorer).
set -eu

REPO="bingryan/rex-explorer"
BIN_DIR="${REX_EXPLORER_BIN_DIR:-$HOME/.local/bin}"
DATA_DIR="${REX_EXPLORER_DATA_DIR:-$HOME/.local/share/rex-explorer}"
# /releases/latest/download/<asset> follows the newest non-prerelease
# release without touching the rate-limited API.
DOWNLOAD_BASE="https://github.com/$REPO/releases/latest/download"

log() { printf 'install.sh: %s\n' "$*" >&2; }
die() { printf 'install.sh: error: %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || command -v wget >/dev/null 2>&1 \
  || die "need curl or wget to download the release"

# ---------------------------------------------------------------- platform

os=$(uname -s)
arch=$(uname -m)
case "$os:$arch" in
  Darwin:arm64)  target="aarch64-apple-darwin" ;;
  Darwin:x86_64) target="x86_64-apple-darwin" ;;
  Linux:x86_64)  target="x86_64-unknown-linux-gnu" ;;
  Darwin:*|Linux:*|*)
    die "unsupported platform: $os $arch.
Prebuilt releases cover macOS arm64/x86_64 and Linux x86_64.
Build from source instead:
  git clone https://github.com/$REPO && cd rex-explorer && cargo build --release" ;;
esac

# ---------------------------------------------------------------- fetch

fetch() {
  # fetch <url> [output-file]; prints to stdout when no file is given.
  if command -v curl >/dev/null 2>&1; then
    if [ "$#" -eq 2 ]; then curl -fsSL "$1" -o "$2"; else curl -fsSL "$1"; fi
  else
    if [ "$#" -eq 2 ]; then wget -q "$1" -O "$2"; else wget -qO- "$1"; fi
  fi
}

# The asset names embed the version, which the redirect endpoint does not
# reveal, so ask the API first; on rate-limit or failure, fall back to the
# final URL of a redirect probe (curl) or the tarball listing in the
# downloaded SHA256SUMS (any fetcher).
resolve_version() {
  release_json=$(fetch "https://api.github.com/repos/$REPO/releases/latest") || release_json=""
  version=$(printf '%s' "$release_json" | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1)
  if [ -z "$version" ] && command -v curl >/dev/null 2>&1; then
    log "GitHub API unavailable; resolving the latest version via redirect"
    location=$(curl -fsSI -o /dev/null -w '%{redirect_url}' \
      "$DOWNLOAD_BASE/SHA256SUMS" 2>/dev/null || true)
    version=$(printf '%s' "$location" | sed -n 's|.*/download/\(v[^/]*\)/SHA256SUMS$|\1|p')
  fi
  if [ -z "$version" ]; then
    log "resolving the latest version from SHA256SUMS"
    fetch "$DOWNLOAD_BASE/SHA256SUMS" >"$tmp/SHA256SUMS" || die "download failed for SHA256SUMS"
    version=$(awk '$NF ~ /^rex-explorer-[0-9][0-9.]*-[a-z0-9_-]*\.tar\.gz$/ {print $NF}' \
      "$tmp/SHA256SUMS" | head -n 1 | sed 's/^rex-explorer-\(v\{0,1\}[0-9][0-9.]*\)-.*/\1/')
    version="v$version"
  fi
  [ -n "$version" ] || die "cannot determine the latest release version"
  printf '%s\n' "$version"
}

tmp=$(mktemp -d) || die "mktemp failed"
trap 'rm -rf "$tmp"' EXIT INT TERM

version=$(resolve_version)
log "latest release: $version"

base="https://github.com/$REPO/releases/download/$version"
tarball="rex-explorer-${version#v}-$target.tar.gz"

log "downloading $tarball"
if [ ! -s "$tmp/SHA256SUMS" ]; then
  fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS" || die "download failed for SHA256SUMS"
fi
fetch "$base/$tarball" "$tmp/$tarball" || die "download failed for $tarball"

# sha256sum writes "<hash>  <file>" (binary mode adds a '*' before the
# name); the release SHA256SUMS uses wider spacing. awk handles all styles.
expected=$(awk -v f="$tarball" '$NF == f {print $1}' "$tmp/SHA256SUMS")
[ -n "$expected" ] || die "$tarball not listed in SHA256SUMS"

# sha256sum on Linux, shasum on macOS.
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/$tarball" | cut -d' ' -f1)
elif command -v shasum >/dev/null 2>&1; then
  actual=$(shasum -a 256 "$tmp/$tarball" | cut -d' ' -f1)
else
  die "need sha256sum or shasum to verify the tarball"
fi
[ "$actual" = "$expected" ] || die "checksum mismatch for $tarball (want $expected, got $actual)"
log "checksum ok"

# ---------------------------------------------------------------- install

dest="$DATA_DIR/$version"
rm -rf "$dest"
mkdir -p "$dest" "$BIN_DIR" || die "cannot create $dest or $BIN_DIR"
tar -xzf "$tmp/$tarball" -C "$dest" || die "extract failed"
# The tarball root is rex-explorer-<version>-<target>/; flatten if present.
root="$dest/rex-explorer-${version#v}-$target"
if [ -d "$root" ]; then
  mv "$root"/* "$dest/" && rmdir "$root"
fi

for binary in rex-explorer rex-explorer-plugin-example rex-explorer-plugin-git rex-explorer-plugin-github rex-explorer-plugin-tasks; do
  src="$dest/bin/$binary"
  [ -f "$src" ] || die "binary missing in tarball: $binary"
  ln -sfn "$src" "$BIN_DIR/$binary"
done

log "installed $version to $dest"
log "binaries linked into $BIN_DIR"
log "lua adapter: $dest/lua/rex-explorer (see README: Rex Terminal setup)"
log "agent skill: $dest/skill/SKILL.md"

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) log "note: $BIN_DIR is not in your PATH; add it with: export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac

log "next steps:"
log "  1. run 'rex-explorer setup' to wire the Lua adapter into ~/.config/rex/init.lua"
log "  2. reload Rex with 'rex config reload'"
log "  3. verify with 'rex-explorer doctor'"
