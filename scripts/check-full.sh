#!/usr/bin/env bash
# All quality gates: scripts/check.sh, dependency checks, then the Terraform gates.
#   scripts/check-full.sh [--fix]
# --fix is passed to scripts/check.sh.
# Tools (cargo-deny, cargo-machete) come from shell.nix: the script re-runs
# itself inside nix-shell unless it is already in one. Not --pure: terraform
# comes from the host PATH.
# Not included: the Lambda build (scripts/build.sh). It needs a cross-compile,
# and `cargo test` already compiles the same code for the host.
set -euo pipefail

cd "$(dirname "$0")/.."
[[ -n "${IN_NIX_SHELL:-}" ]] || exec nix-shell --run "$PWD/scripts/check-full.sh $*"

./scripts/check.sh "$@"

# Unused dependencies in Cargo.toml.
cargo machete
# deny.toml: RustSec advisories, license allow list, duplicate versions, crate sources.
# Advisories need network access to fetch the RustSec database.
cargo deny check

terraform fmt -check -recursive terraform
# -backend=false: downloads the providers only; no state, no AWS credentials.
# terraform/.terraform/ and the lock file are git-ignored.
terraform -chdir=terraform init -backend=false -input=false >/dev/null
terraform -chdir=terraform validate
