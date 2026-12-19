#!/usr/bin/env bash
# Build the Lambda artifact: dist/bootstrap (launcher) + dist/skills-server + dist/authorizer
# (the API Gateway authorizer) + dist/skills/.
# Pass --no-skills to leave skills out (S3 mode: see docs/documents/operations/skills-from-s3.md).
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
# Embedded in the binary (served at /version). Computed outside the pure shell, which has no git.
if [[ -z "${GIT_SHA:-}" ]]; then
  GIT_SHA=$(git rev-parse --short=12 HEAD)$([[ -z $(git status --porcelain) ]] || echo -dirty)
  export GIT_SHA
fi
[[ -n "${IN_NIX_SHELL:-}" ]] || exec nix-shell --pure --keep GIT_SHA --run "$PWD/scripts/build.sh $*"

cargo lambda build --release --arm64 --bin skills-server --bin authorizer

rm -rf dist
mkdir -p dist
cp lambda/bootstrap dist/bootstrap
for bin in skills-server authorizer; do
  cp "target/lambda/$bin/bootstrap" "dist/$bin"
  chmod 755 "dist/$bin"
done
chmod 755 dist/bootstrap
if [[ $BUNDLE_SKILLS == 1 ]]; then cp -R skills dist/skills; fi

echo "dist/ ready ($GIT_SHA):"
find dist -type f | sort
