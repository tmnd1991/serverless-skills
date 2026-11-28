#!/usr/bin/env bash
# Build the Lambda artifact: dist/bootstrap + dist/skills/.
# Pass --no-skills to leave skills out (S3 mode: see scripts/publish-skills.sh).
# Tools (cargo-lambda, Zig, rustup) come from shell.nix: the script re-runs
# itself inside nix-shell unless it is already in one.
set -euo pipefail

cd "$(dirname "$0")/.."
BUNDLE_SKILLS=1
case "${1:-}" in
  "") ;;
  --no-skills) BUNDLE_SKILLS=0 ;;
  *) echo "usage: $0 [--no-skills]" >&2; exit 2 ;;
esac
[[ -n "${IN_NIX_SHELL:-}" ]] || exec nix-shell --pure --run "$PWD/scripts/build.sh $*"
BIN=skills-server

cargo lambda build --release --arm64 --bin "$BIN"

rm -rf dist
mkdir -p dist
cp "target/lambda/$BIN/bootstrap" dist/bootstrap
chmod 755 dist/bootstrap
if [[ $BUNDLE_SKILLS == 1 ]]; then cp -R skills dist/skills; fi

echo "dist/ ready:"
find dist -type f | sort
