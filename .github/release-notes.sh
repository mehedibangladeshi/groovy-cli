#!/usr/bin/env bash
# Usage: release-notes.sh TAG
# Fails unless TAG is v<version in Cargo.toml> and CHANGELOG.md has a section
# for that version; prints the section. Run from the repository root.
set -euo pipefail

tag=${1:?usage: release-notes.sh TAG}
version=$(awk '/^\[/ { p = /^\[package\]/ } p && /^version *=/ { split($0, q, "\""); print q[2]; exit }' Cargo.toml)

if [[ -z "$version" || "$tag" != "v$version" ]]; then
  echo "error: tag $tag does not match Cargo.toml version '$version'" >&2
  exit 1
fi

notes=$(awk -v head="## [$version]" '
  /^## / || /^\[[^]]*\]:/ { found = index($0, head) == 1; next }
  found
' CHANGELOG.md)

if [[ -z "${notes//[[:space:]]/}" ]]; then
  echo "error: CHANGELOG.md has no notes for $version" >&2
  exit 1
fi

printf '%s\n' "$notes"
