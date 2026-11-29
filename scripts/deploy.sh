#!/usr/bin/env bash
# Build and deploy the Lambda. Never uploads skills to S3.
#   scripts/deploy.sh [--no-skills] [terraform apply args...]
# Use --no-skills in S3 mode. Then curls /version.
set -euo pipefail

cd "$(dirname "$0")/.."
BUILD_FLAG=
if [[ ${1:-} == --no-skills ]]; then BUILD_FLAG=--no-skills; shift; fi
[[ -z $(git status --porcelain) ]] || echo "warning: uncommitted changes, deploying a -dirty build" >&2

./scripts/build.sh $BUILD_FLAG
terraform -chdir=terraform apply "$@"

echo "live version: $(curl -fsS "$(terraform -chdir=terraform output -raw function_url)version")"
