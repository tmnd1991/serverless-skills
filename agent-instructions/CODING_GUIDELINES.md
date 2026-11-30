# Coding Guidelines

## Technology Stack

- Rust, edition 2024, stable toolchain (`rust-toolchain.toml`).
- [rmcp](https://github.com/modelcontextprotocol/rust-sdk) for the MCP server, axum for HTTP, tokio as runtime.
- AWS SDK for Rust (`aws-sdk-s3`) for the optional S3 skills source.
- Azure SDK for Rust (`azure_storage_blob`, `azure_identity`, `azure_core`) for the optional Azure Blob skills source.
- AWS Lambda (`provided.al2023`, arm64) behind the AWS Lambda Web Adapter.
- Azure Functions Flex Consumption (Linux, x86-64) with the binary as a custom handler (`azure/host.json`).
- Terraform `>= 1.6`: `terraform/aws/` with the `aws`, `archive` and `random` providers, and `terraform/azure/` with the `azurerm`, `archive` and `random` providers.
- Nix (`shell.nix`) with cargo-lambda and Zig for the Lambda and Azure builds, and cargo-deny and cargo-machete for the dependency gates.

## Development Setup

- Nix is the default environment. Install [Nix](https://nixos.org/download/), then enter `shell.nix`
  with `nix-shell`, or with direnv: run `direnv allow` once and `.envrc` loads it on `cd`.
- The scripts also run on the host, but the host then needs the same tools. `scripts/check.sh` prints
  a hint outside nix. `scripts/check-full.sh` stops if `cargo-deny` or `cargo-machete` is missing.
  On macOS, `cargo test` outside nix fails to link (`library not found for -liconv`).
- Local run: `MCP_BEARER_TOKEN=dev-token cargo run` inside the nix shell. See README.md § Local development.
- Build: `scripts/build.sh aws` or `scripts/build.sh azure`. The cloud argument is required. The script always
  re-runs itself in `nix-shell --pure`, so the artifact comes from the pinned toolchain.
- Terraform gates: a `terraform` binary on `PATH`. No AWS or Azure credentials are needed.

## Project Commands

The quality gates. Agents run exactly these.

Agents run `cargo` and `scripts/check*.sh` as `nix-shell --run '<command>'`, unless `IN_NIX_SHELL` is set.

- `scripts/check.sh [--fix]`: fast feedback loop. Runs `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings` and `cargo test`.
  `--fix` first runs `cargo fmt` and `cargo clippy --fix`.
  Lint levels live in `Cargo.toml` `[lints]` and `clippy.toml`.
- `scripts/check-full.sh [--fix]`: run before a pull request and after large changes.
  Runs `scripts/check.sh` (with `--fix` if given), then the dependency gates, then
  `terraform fmt -check -recursive terraform`, then `terraform init -backend=false` and `terraform validate`
  in `terraform/aws` and in `terraform/azure`.
  Dependency gates: `cargo machete` (unused dependencies) and `cargo deny check` (`deny.toml`:
  RustSec advisories, license allow list, duplicate versions as warnings, crates.io only).
  The advisory check needs network access.
  A new license or an advisory without a fix fails the gate. Add it to `deny.toml` on purpose,
  with a `reason` for each advisory ignore.

`scripts/check-full.sh` does not build the deployment artifacts. To check them, run `scripts/build.sh aws` and `scripts/build.sh azure`.

CI: `.github/workflows/check.yml` runs `nix-shell --run scripts/check-full.sh` on every pull request and on each push to `main`.
It installs the latest terraform 1.x with `hashicorp/setup-terraform`. Run the gates locally before you push.

---

Version Control: see [VERSION_CONTROL.md](./VERSION_CONTROL.md).

---

## Coding Rules

- Follow SOLID, KISS and YAGNI principles.
- Compose small types. Add a trait only at a seam that needs a second implementation.
  Example: `SkillSource` lets tests replace S3 or Blob Storage with a fake.
- Write Rust as [RUST_GUIDELINES.md](./RUST_GUIDELINES.md) states: types, errors, configuration, logging and lints.
- `#[allow]` is forbidden; use `#[expect(..., reason = "...")]`.

---

## Tests

Each new feature or bugfix has tests.

Test levels and where they live:

- Unit: a `#[cfg(test)] mod tests` block at the bottom of the module under test (`src/<module>.rs`).
  Pure logic, or a temporary directory from `tempfile`. No network, no AWS or Azure, no running server.
- Integration: one file per area in `tests/` (for example `tests/http.rs`).
  Uses only the public API of the `skills_server` crate.
  Starts the real router on a random loopback port and calls it with `reqwest`.
- System: none in the repository. The deployed Lambda or Azure function app is checked by hand
  (README.md § Test the AWS deployment, § Test the Azure deployment).

Rules:

- A test needing more than one level goes in the highest one.
- Tests never call AWS or Azure. Replace S3 or Blob Storage with a fake `SkillSource`.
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
