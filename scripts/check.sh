#!/usr/bin/env bash
# Fast quality gates: format, lint, tests.
#   scripts/check.sh [--fix]
# --fix formats the code and applies clippy suggestions before the gates run.
set -euo pipefail

cd "$(dirname "$0")/.."
case "${1:-}" in
  "") FIX=0 ;;
  --fix) FIX=1 ;;
  *) echo "usage: $0 [--fix]" >&2; exit 2 ;;
esac

if [[ $FIX == 1 ]]; then
  cargo clippy --all-targets --fix --allow-dirty --allow-staged
  cargo fmt
fi

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
