#!/usr/bin/env bash
# Build the artifact for one cloud:
#   scripts/build.sh aws   [--no-skills]  → dist/aws/bootstrap (arm64) + dist/aws/skills/
#   scripts/build.sh azure [--no-skills]  → dist/azure/skills-server (x86-64) + host.json + skills/
# Pass --no-skills to leave skills out (S3 or Blob mode: see README).
# Tools (cargo-lambda, Zig, rustup) come from shell.nix: the script re-runs
# itself inside nix-shell unless it is already in one.
set -euo pipefail

cd "$(dirname "$0")/.."
usage() { echo "usage: $0 aws|azure [--no-skills]" >&2; exit 2; }
[[ $# -ge 1 && $# -le 2 ]] || usage
CLOUD=$1
case "$CLOUD" in
  aws | azure) ;;
  *) usage ;;
esac
BUNDLE_SKILLS=1
case "${2:-}" in
  "") ;;
  --no-skills) BUNDLE_SKILLS=0 ;;
  *) usage ;;
esac
# Embedded in the binary (served at /version). Computed outside the pure shell, which has no git.
if [[ -z "${GIT_SHA:-}" ]]; then
  GIT_SHA=$(git rev-parse --short=12 HEAD)$([[ -z $(git status --porcelain) ]] || echo -dirty)
  export GIT_SHA
fi
[[ -n "${IN_NIX_SHELL:-}" ]] || exec nix-shell --pure --keep GIT_SHA --run "$PWD/scripts/build.sh $*"
BIN=skills-server
OUT=dist/$CLOUD

# cargo lambda cross-compiles with Zig against an old glibc, so the binary
# also runs on the Azure Functions Linux workers.
case "$CLOUD" in
  aws) cargo lambda build --release --arm64 --bin "$BIN"; EXE=bootstrap ;;
  azure) cargo lambda build --release --x86-64 --bin "$BIN"; EXE=$BIN ;;
esac

rm -rf "$OUT"
mkdir -p "$OUT"
cp "target/lambda/$BIN/bootstrap" "$OUT/$EXE"
chmod 755 "$OUT/$EXE"
if [[ $CLOUD == azure ]]; then cp azure/host.json "$OUT/host.json"; fi
if [[ $BUNDLE_SKILLS == 1 ]]; then cp -R skills "$OUT/skills"; fi

echo "$OUT/ ready ($GIT_SHA):"
find "$OUT" -type f | sort
