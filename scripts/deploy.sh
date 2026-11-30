#!/usr/bin/env bash
# Build and deploy one cloud. Never uploads skills to S3 or Blob Storage.
#   scripts/deploy.sh aws|azure [--no-skills] [terraform apply args...]
# Use --no-skills in S3 or Blob mode. Then curls /version.
# azure: terraform apply creates the infrastructure and the zip, then the
# Azure CLI uploads the zip (log in first with `az login`).
set -euo pipefail

cd "$(dirname "$0")/.."
usage() { echo "usage: $0 aws|azure [--no-skills] [terraform apply args...]" >&2; exit 2; }
CLOUD=${1:-}
case "$CLOUD" in
  aws | azure) shift ;;
  *) usage ;;
esac
BUILD_FLAG=
if [[ ${1:-} == --no-skills ]]; then BUILD_FLAG=--no-skills; shift; fi
[[ -z $(git status --porcelain) ]] || echo "warning: uncommitted changes, deploying a -dirty build" >&2
TF=terraform/$CLOUD
out() { terraform -chdir="$TF" output -raw "$1"; }

./scripts/build.sh "$CLOUD" $BUILD_FLAG
terraform -chdir="$TF" apply "$@"
if [[ $CLOUD == azure ]]; then
  az functionapp deployment source config-zip \
    --resource-group "$(out resource_group)" --name "$(out function_app_name)" --src "$(out package_zip)"
fi

echo "live version: $(curl -fsS "$(out function_url)version")"
