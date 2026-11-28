#!/usr/bin/env bash
# Build the Lambda artifact: dist/bootstrap + dist/skills/.
# Tools (cargo-lambda, Zig, rustup) come from shell.nix: the script re-runs
# itself inside nix-shell unless it is already in one.
set -euo pipefail

cd "$(dirname "$0")/.."
[[ -n "${IN_NIX_SHELL:-}" ]] || exec nix-shell --pure --run "$PWD/scripts/build.sh"
BIN=skills-server

cargo lambda build --release --arm64 --bin "$BIN"

rm -rf dist
mkdir -p dist
cp "target/lambda/$BIN/bootstrap" dist/bootstrap
chmod 755 dist/bootstrap
cp -R skills dist/skills

echo "dist/ ready:"
find dist -type f | sort
