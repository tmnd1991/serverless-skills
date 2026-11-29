#!/usr/bin/env bash
# All quality gates: scripts/check.sh, then the Terraform gates.
#   scripts/check-full.sh
# Not included: the Lambda build (scripts/build.sh). It needs Nix and a
# cross-compile, and `cargo test` already compiles the same code for the host.
set -euo pipefail

cd "$(dirname "$0")/.."
./scripts/check.sh

terraform fmt -check -recursive terraform
# -backend=false: downloads the providers only; no state, no AWS credentials.
# terraform/.terraform/ and the lock file are git-ignored.
terraform -chdir=terraform init -backend=false -input=false >/dev/null
terraform -chdir=terraform validate
