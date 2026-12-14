# Keep the bearer token and the bundle signing key in Secrets Manager

Issue: [#60](https://github.com/tmnd1991/serverless-skills/issues/60)

## Goal

The static bearer token and the bundle signing key must not be readable in the Lambda environment
or in the Terraform state. Done means that both live only in AWS Secrets Manager, a launcher
script loads them at cold start, and every acceptance criterion below passes.

## Current state

- `terraform/main.tf` generates both with `random_password` and sets them as `MCP_BEARER_TOKEN` and
  `BUNDLE_SIGNING_KEY`. Anyone with `lambda:GetFunctionConfiguration` can read them.
- Both values, and the `bearer_token` output, are in clear text in the state (risk R1 in
  `docs/ARCHITECTURE.md`). The state bucket is versioned, so old state versions keep them.
- The server reads both as plain environment variables and knows nothing about AWS secrets.
- The Lambda zip holds the server as `bootstrap`. `provided.al2023` runs any executable with that
  name. `AWS_LAMBDA_EXEC_WRAPPER` does not work on this runtime.
- The GitHub Actions deploy role (`terraform/bootstrap/main.tf`) cannot create resources, change
  IAM or access Secrets Manager.

## Approach

**Terraform.** An `ephemeral "random_password"` generates each value. An
`aws_secretsmanager_secret_version` stores it through `secret_string_wo`, which Terraform never
writes to the state or the plan. The function role gets `secretsmanager:GetSecretValue` on these two
secrets only. The default `aws/secretsmanager` key encrypts them.

**Launcher.** `bootstrap` becomes a Bash script, `lambda/bootstrap`, and the server ships beside it as
`skills-server`. At cold start the script:

1. reads each secret with `curl --aws-sigv4`, signed with the function role's credentials, both in
   parallel, with a 2 s limit;
2. exports them as `MCP_BEARER_TOKEN` and `BUNDLE_SIGNING_KEY`;
3. replaces itself with the server (`exec`), so SIGTERM still reaches the server.

Credentials go to `curl` on standard input, not as arguments. A Bash regex extracts the value, which is
safe because both secrets are alphanumeric. Terraform sets the variables that the script reads:

| Variable | Value |
|---|---|
| `MCP_BEARER_TOKEN_SECRET_ARN`, `MCP_BEARER_TOKEN_SECRET_VERSION` | ARN and version ID of the token |
| `BUNDLE_SIGNING_KEY_SECRET_ARN`, `BUNDLE_SIGNING_KEY_SECRET_VERSION` | ARN and version ID of the key |

The Rust code, its variables and its dependencies do not change. The exported values exist only in
the running process, so the function configuration shows ARNs and no secrets.

**Rotation.** `terraform apply -replace=aws_secretsmanager_secret_version.bearer` (or
`.bundle_key`) stores a new value. The new version ID changes the function environment, so Lambda
replaces all warm instances and none keeps the old value.

Decided with the owner: remove the secrets from the state too, use Secrets Manager, and keep the
Rust code independent of it.

Rejected:

- SSM SecureString with the default key: AWS's `ReadOnlyAccess` policy allows `ssm:Get*`, and the
  `aws/ssm` key lets every principal in the account decrypt. It does not allow
  `secretsmanager:GetSecretValue`.
- SSM with a customer-managed key: one more key and key policy to maintain, at a similar price.
- A version-number variable for rotation: a local `terraform.tfvars` and the GitHub Actions deploy
  could disagree, and each deploy would then rotate the secret again.
- Fetching the secrets in the Rust server: it ties the server to AWS Secrets Manager.
- The AWS Parameters and Secrets Lambda extension: a second layer to keep current, and users report
  `not ready to serve traffic` errors when it is called during start-up.
- A separate Rust launcher: a second binary and an AWS SDK dependency. It is the fallback if T1 fails.
- Reading the current version without pinning it: warm instances would keep the old value after a
  rotation.

## Impact

| Component | Impact | Files |
|---|---|---|
| Lambda artifact | `bootstrap` is the launcher script; the server is `skills-server` | new `lambda/bootstrap`, `scripts/build.sh` |
| Terraform module | Two secrets, role policy, function environment, `SKILLS_START_TIMEOUT_SECS`; Terraform `>= 1.11`, `random ~> 3.7` | `terraform/main.tf`, `terraform/versions.tf`, `terraform/.terraform.lock.hcl` |
| Terraform output | **`bearer_token` is replaced by `bearer_token_secret` (the secret name) — breaking** | `terraform/outputs.tf` |
| Secret values | **Both change once at rollout: every static-token client needs the new token, and issued bundle links stop working — breaking** | — |
| Rotation commands | **New `-replace` addresses — breaking** | docs |
| Deploy role | Access to the metadata of the two secrets, for the Terraform refresh | `terraform/bootstrap/main.tf` |
| Tests | Integration tests that run the script against a local fake Secrets Manager | `tests/bootstrap.rs`, `.github/workflows/check.yml` (path list), `shell.nix` if it lacks `curl` |
| Docs and site | Configuration, deploy, rotation, reading the token, R1 | `docs/ARCHITECTURE.md`, `docs/documents/operations/`, `docs/documents/usage/connect-a-client.md`, `agent-instructions/CODING_GUIDELINES.md`, `site/get-started.html`, `site/assets/site.js` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| The merge starts a GitHub Actions deploy, whose role cannot create the secrets | High | Med | Follow Rollout: apply from a workstation before approving that deploy |
| Secrets Manager is unavailable at cold start, so the instance does not start | Low | High | Same behaviour as S3 mode today: the next request retries; warm instances are unaffected |
| The runtime image's `curl` does not support `--aws-sigv4` | Low | High | T1 checks it before any other work; the fallback needs a new approval |
| The fetch runs before the skills load and makes cold starts slower | High | Low | Both calls run in parallel with a 2 s limit; compare the init duration before and after rollout |
| S3 mode: the skills get 2 s less to load at cold start (`timeout` - 4) | High | Low | The launcher can use those 2 s; raise `timeout` for large tarballs |
| Rolling back to the old code generates new secrets again | Low | Med | Documented; clients need the token again |

Cost: about $0.80 per month for two secrets.

## Acceptance criteria

### AC-1: The launcher passes the secrets to the server
**Given** a fake Secrets Manager that holds both secrets, and a stub `skills-server` that prints its
environment
**When** `lambda/bootstrap` runs
**Then** the stub sees both values in `MCP_BEARER_TOKEN` and `BUNDLE_SIGNING_KEY`, and each request
named the configured ARN and version and was signed

### AC-2: A failed fetch stops the start
**Given** a fake Secrets Manager that answers `400` with `AccessDeniedException` for one secret
**When** the script runs
**Then** it exits non-zero, names that secret's ARN on stderr, and does not start the server

### AC-3: A secret that never answers does not hang the start
**Given** a fake Secrets Manager that does not answer
**When** the script runs
**Then** it exits non-zero within 4 s and does not start the server

### AC-4: Missing configuration stops the start
**Given** one of the four variables is unset
**When** the script runs
**Then** it exits non-zero, names the variable on stderr, and sends no request for that secret

### AC-5: Nothing leaks
**Given** the runs of AC-1 and AC-2
**When** the script's own output is searched for the secrets and the AWS credentials
**Then** none is found

### AC-6: The server is unchanged
**Given** this change
**When** the existing tests run
**Then** they pass without edits, and `src/` and `Cargo.toml` `[dependencies]` have no difference

### AC-7: No secret in the environment or the state
**Given** the deployed function after rollout
**When** `aws lambda get-function-configuration` and `terraform state pull` are searched for the
current token and key
**Then** neither value is found, and `/mcp` answers `200` with the token from Secrets Manager

### AC-8: Rotation takes effect at once
**Given** the deployed function and its current token
**When** `terraform apply -replace=aws_secretsmanager_secret_version.bearer` ends
**Then** `/mcp` answers `401` to the old token and `200` to the new one

### AC-9: The GitHub Actions deploy still works
**Given** the rollout is complete
**When** the deploy workflow runs for `main`
**Then** it succeeds and the version IDs of both secrets do not change

AC-1 to AC-5 are automated tests. AC-6 is checked with the existing
tests and the diff. AC-7 to AC-9 are checked by hand on the deployment after the merge, because the
repository has no system tests.

## Tasks

- [x] T1 — Check in `public.ecr.aws/lambda/provided:al2023` (arm64) that `bash`, `sed` and
  `curl --aws-sigv4` work. If not, stop and ask the owner. Blocks all other tasks.
- [x] T2 — Write `tests/bootstrap.rs`, then `lambda/bootstrap`, and package both files in
  `scripts/build.sh` (depends on T1). — AC-1 to AC-6
- [x] T3 — Change the Terraform module: ephemeral passwords, secrets with
  `recovery_window_in_days = 0`, role policy, environment, output and version constraints
  (depends on T2). — AC-7, AC-8
- [x] T4 — Give the deploy role `secretsmanager:DescribeSecret`, `GetResourcePolicy` and
  `ListSecretVersionIds` on the two secrets. — AC-9
- [x] T5 — Update the docs and the site, including the new rotation and token commands, R1 and the
  rollout steps (depends on T3, T4).
- [x] T6 — Write ADR 0007 on where the secrets live. Approval of this plan is approval to create it.
- [x] T7 — Record the `ReadOnlyAccess` and `aws/ssm` behaviour as a fact in `docs/facts/`.
- [x] T8 — Run `scripts/check-full.sh` and `scripts/build.sh`, then move this plan to
  `backlog/done/` in the pull request (depends on T1 to T7).

## Rollout

The owner runs these steps after the merge:

1. Leave the GitHub Actions deploy of the merge waiting for approval.
2. Apply `terraform/bootstrap/` with admin credentials.
3. Run `./scripts/deploy.sh --no-skills` from a workstation with admin credentials and the same
   variables as the workflow.
4. Give the new token to the static-token clients. Check AC-7 and AC-8.
5. Approve the waiting deploy. Check AC-9.

Old state versions still hold the old values, which no longer work after step 3.

## Out of scope

- Automatic or scheduled rotation, and a period in which the old and new token both work.
- A customer-managed KMS key.
- Deployments with Entra only, without a static token.
- Deleting old state versions.
