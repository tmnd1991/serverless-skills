#!/usr/bin/env bash
# Build the Lambda artifact: dist/bootstrap + dist/skills/.
# Requires cargo-lambda (https://www.cargo-lambda.info) — it cross-compiles
# for arm64 via Zig, so no Docker is needed.
set -euo pipefail

cd "$(dirname "$0")/.."
BIN=skills-server

cargo lambda build --release --arm64 --bin "$BIN"

rm -rf dist
mkdir -p dist
cp "target/lambda/$BIN/bootstrap" dist/bootstrap
chmod 755 dist/bootstrap
cp -R skills dist/skills

echo "dist/ ready:"
find dist -type f | sort
