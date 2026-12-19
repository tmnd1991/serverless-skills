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
# Pin allowed_hosts to the API host. Terraform cannot do it: the function would depend on
# the API, which depends on the function. The first apply has no API yet and keeps the default.
# allowed_hosts in terraform.tfvars or -var overrides this value.
if [[ -z ${TF_VAR_allowed_hosts:-} ]]; then
  url=$(terraform -chdir=terraform output -raw api_url || true)
  if [[ $url =~ ^https://([A-Za-z0-9.-]+)/([A-Za-z0-9_-]+/)?$ ]]; then
    export TF_VAR_allowed_hosts=${BASH_REMATCH[1]}
    echo "allowed_hosts default: $TF_VAR_allowed_hosts"
  else
    echo "warning: no API URL in the state, allowed_hosts not pinned: deploy again to pin it" >&2
  fi
fi
terraform -chdir=terraform apply "$@"

echo "live version: $(curl -fsS "$(terraform -chdir=terraform output -raw api_url)version")"
