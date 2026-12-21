#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# Archive only this standalone repository, including the full Rust workspace.
set -euo pipefail
cd "$(dirname "$0")/.."
version="$(node -p "require('./package.json').version")"
if [ -n "$(git status --porcelain --untracked-files=normal)" ]; then
  echo "Commit the matching sources before packaging." >&2
  exit 1
fi
for path in LICENSE LICENSE-GPL-3.0 NOTICE README.md native/Cargo.lock native/opencot-llm-rs/NOTICE THIRD-PARTY-RUST.html; do
  git cat-file -e "HEAD:kernel/$path"
done
mkdir -p dist
out="dist/opencot-$version-relink-src.tar.gz"
git archive --format=tar.gz --prefix="opencot-agent-$version/" -o "$out" HEAD
echo "$out"
