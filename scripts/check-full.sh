#!/usr/bin/env bash
# All quality gates: scripts/check.sh, dependency checks, then the Terraform gates.
#   scripts/check-full.sh [--fix]
# --fix is passed to scripts/check.sh.
# Run it inside nix-shell or direnv: shell.nix provides cargo-deny and
# cargo-machete. terraform comes from the host PATH.
# Not included: the Lambda build (scripts/build.sh). It needs a cross-compile,
# and `cargo test` already compiles the same code for the host.
set -euo pipefail

cd "$(dirname "$0")/.."
./scripts/check.sh "$@"

for tool in cargo-machete cargo-deny; do
  command -v "$tool" >/dev/null || { echo "$tool not found: run inside nix-shell (shell.nix provides it)" >&2; exit 1; }
done

# Unused dependencies in Cargo.toml.
cargo machete
# deny.toml: RustSec advisories, license allow list, duplicate versions, crate sources.
# Advisories need network access to fetch the RustSec database.
cargo deny check

terraform fmt -check -recursive terraform
# One root module per cloud.
# -backend=false: downloads the providers only; no state, no cloud credentials.
# terraform/*/.terraform/ and the lock files are git-ignored.
for module in terraform/aws terraform/azure; do
  terraform -chdir="$module" init -backend=false -input=false >/dev/null
  terraform -chdir="$module" validate
done
