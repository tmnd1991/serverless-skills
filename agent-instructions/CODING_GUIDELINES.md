# Coding Guidelines

## Technology Stack

- Rust, edition 2024, stable toolchain (`rust-toolchain.toml`).
- [rmcp](https://github.com/modelcontextprotocol/rust-sdk) for the MCP server, axum for HTTP, tokio as runtime.
- AWS SDK for Rust (`aws-sdk-s3`) for the optional S3 skills source.
- AWS Lambda (`provided.al2023`, arm64) behind the AWS Lambda Web Adapter.
- Terraform `>= 1.6` with the `aws`, `archive` and `random` providers (`terraform/`).
- Nix (`shell.nix`) with cargo-lambda and Zig for the Lambda build.

## Development Setup

- Local build and tests: a stable Rust toolchain (rustup reads `rust-toolchain.toml`).
- Local run: `MCP_BEARER_TOKEN=dev-token cargo run`. See README.md § Local development.
- Lambda build: install [Nix](https://nixos.org/download/), then run `scripts/build.sh`.
  The script re-runs itself in `nix-shell --pure`.
- Terraform gates: a `terraform` binary on `PATH`. No AWS credentials are needed.

## Project Commands

The quality gates. Agents run exactly these.

- `scripts/check.sh [--fix]`: fast feedback loop. Runs `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings` and `cargo test`.
  `--fix` first runs `cargo fmt` and `cargo clippy --fix`.
- `scripts/check-full.sh`: run before a pull request and after large changes.
  Runs `scripts/check.sh`, then `terraform fmt -check -recursive`, `terraform init -backend=false`
  and `terraform validate`.

`scripts/check-full.sh` does not build the Lambda artifact. To check it, run `scripts/build.sh`.

<!-- TODO(owner): no CI workflow exists in .github/. Add one that runs scripts/check-full.sh, then update this section. -->

---

Version Control: see [VERSION_CONTROL.md](./VERSION_CONTROL.md).

---

## Coding Rules

- Follow SOLID, KISS and YAGNI principles.
- Compose small types. Add a trait only at a seam that needs a second implementation.
  Example: `SkillSource` lets tests replace S3 with a fake.
- Keep types immutable by default. Use `mut` and interior mutability (`Mutex`, atomics) only where state changes.
- Express intent through names. Comments and doc comments explain why, not what.
- Return errors with `anyhow::Result` and add context with `anyhow::Context`.
  Do not use `unwrap()` outside tests. Use `expect("<reason>")` only where failure is a bug.
- Log with `tracing` macros and structured fields. Logs are JSON on stdout.
- Code must pass `cargo fmt` and `cargo clippy --all-targets -- -D warnings` with no `#[allow]` added
  unless a comment states why.

---

## Tests

Each new feature or bugfix has tests.

Test levels and where they live:

- Unit: a `#[cfg(test)] mod tests` block at the bottom of the module under test (`src/<module>.rs`).
  Pure logic, or a temporary directory from `tempfile`. No network, no AWS, no running server.
- Integration: one file per area in `tests/` (for example `tests/http.rs`).
  Uses only the public API of the `skills_server` crate.
  Starts the real router on a random loopback port and calls it with `reqwest`.
- System: none in the repository. The deployed Lambda is checked by hand (README.md § Test the deployment).

Rules:

- A test needing more than one level goes in the highest one.
- Tests never call AWS. Replace S3 with a fake `SkillSource`.
- One `mod tests` per source module. One integration test file per area under test.
- Test names are snake_case sentences: the subject, then the expected behaviour.
  Examples: `healthz_is_public`, `failing_refresh_keeps_old_skills`, `install_skips_unsafe_entries_and_replaces_root`.
- Use `#[tokio::test]` for async tests and `#[test]` for sync tests.
- Keep test helpers (fixtures, fakes, request builders) in the file that uses them. No shared test-support module.

---

## Definition of Done

- All quality gates in [Project Commands](#project-commands) pass.
- Architectural boundaries are met (see [ARCHITECTURE.md](../docs/ARCHITECTURE.md)).
- The documentation is up to date with the change: `README.md`, `CONTRIBUTING.md`, `AGENTS.md`, `docs/`
  and the sample skills in `skills/` describe the repository as it is after the merge.
- An architectural decision taken or changed by the pull request is recorded as an ADR in
  `docs/documents/architecture/adr/`, or its ADR is updated or superseded.
