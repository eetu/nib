#!/usr/bin/env bash
# `just release X.Y.Z`: open the release pull request. From an up-to-date main, on a branch named
# for the version: the Cargo workspace and the npm packages bumped, CHANGELOG.md's [Unreleased]
# dated with its link. CI's Release check holds those to one version, and once the pull request
# is green its Ship job squash-merges it, tags vX.Y.Z and starts the release. `--draft` opens a
# draft instead, which is neither checked nor shipped until marked ready.
set -euo pipefail

version="${1:?usage: just release X.Y.Z [--draft]}"
draft="${2:-}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || {
  echo "not a version: $version"
  exit 1
}
cd "$(git rev-parse --show-toplevel)"

[ -z "$(git status --porcelain)" ] || { echo "the working tree has changes"; exit 1; }
git fetch --quiet origin main --tags
[ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] ||
  { echo "check out an up-to-date main first"; exit 1; }
! git rev-parse -q --verify "refs/tags/v$version" >/dev/null || { echo "v$version exists"; exit 1; }
grep -q '^## \[Unreleased\]' CHANGELOG.md || { echo "CHANGELOG.md has no [Unreleased]"; exit 1; }

branch="release/$version"
git switch --create "$branch"

# The workspace version: the first `version =` after `[workspace.package]`.
awk -v v="$version" '/^\[workspace\.package\]/ {w = 1}
  w && /^version *=/ && !done {print "version = \"" v "\""; done = 1; next} {print}' \
  Cargo.toml >Cargo.toml.tmp && mv Cargo.toml.tmp Cargo.toml
cargo update --workspace --quiet # Cargo.lock records the workspace members' versions
# frontend/package.json mirrors it; a regex rather than a JSON round-trip keeps the file's layout.
node -e 'const fs = require("fs"), f = "frontend/package.json";
  fs.writeFileSync(f, fs.readFileSync(f, "utf8").replace(/"version": "[^"]*"/,
    `"version": "${process.argv[1]}"`));' "$version"
(cd npm && node .yarn/releases/yarn-*.cjs sync-version)

# [Unreleased] becomes this version, dated; its link compares with the previous tag, if any.
prev=$(git tag --list 'v*' --sort=-v:refname | head -n 1)
if [ -n "$prev" ]; then link="https://github.com/eetu/nib/compare/$prev...v$version"
else link="https://github.com/eetu/nib/releases/tag/v$version"; fi
today=$(date +%Y-%m-%d)
awk -v v="$version" -v d="$today" -v link="$link" '
  /^## \[Unreleased\]/ {print "## [Unreleased]\n\n## [" v "] - " d; next}
  /^\[Unreleased\]: / {print "[Unreleased]: https://github.com/eetu/nib/compare/v" v "...HEAD"
                       print "[" v "]: " link; next}
  {print}' CHANGELOG.md >CHANGELOG.md.tmp && mv CHANGELOG.md.tmp CHANGELOG.md

git commit --quiet --all --message "nib $version"
git push --quiet --set-upstream origin "$branch"
gh pr create --base main --head "$branch" --title "nib $version" ${draft:+--draft} \
  --body "Release $version. CI's Ship job merges this, tags v$version and publishes once green."
