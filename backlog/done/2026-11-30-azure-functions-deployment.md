# Add Azure Functions as a second deployment target

## Goal

Deploy the skills-server to Azure Functions as well as to AWS Lambda. The Azure deployment uses
the Flex Consumption plan with the binary as a custom handler. Microsoft Entra ID built-in
authentication protects it. Skills come from the zip package (bundled) or from a tarball in Azure
Blob Storage that refreshes without a redeploy, like S3 mode on AWS.

## Current state

- Only AWS exists: `terraform/` is the AWS root module, and its local state is
  `terraform/terraform.tfstate` (README § State, ARCHITECTURE.md § 4).
- `scripts/build.sh [--no-skills]` builds arm64 for Lambda into `dist/`.
  `scripts/deploy.sh [--no-skills] [terraform args]` builds and runs `terraform apply`.
- `src/main.rs` always requires `MCP_BEARER_TOKEN`. `build_router` always adds `require_bearer`
  on `/mcp` (`src/lib.rs`, `src/auth.rs`).
- `SkillSource` is the extension point for skill sources (ARCHITECTURE.md § 3.3). `S3Source`
  downloads with `If-None-Match`, and the free function `install` unpacks safely. A Blob source
  can reuse `install` and `Refresher` unchanged.
- The knowledge base (`docs/facts/`, `docs/documents/`) is empty. No ADR files exist.

Facts from Microsoft and provider docs, read 2026-11-30:

- Self-hosted MCP servers run on Azure Functions as custom handlers. This is public preview. The
  server must be stateless, use streamable HTTP, and be hosted on the Flex Consumption plan
  (`articles/azure-functions/self-hosted-mcp-servers.md`).
- `host.json` with `"configurationProfile": "mcp-custom-handler"` turns on proxying, routes
  `{*route}` to the handler, and sets `routePrefix` to `""`. So `/mcp`, `/healthz` and `/version`
  keep their paths. `customHandler.port` must match the port the server listens on.
- Flex Consumption runs on Linux only. Instance memory is 512, 2048 or 4096 MB. The custom
  handler runtime version is `1.0`. Custom handlers on Flex became GA in November 2025.
- Linux Consumption retires on 2028-09-30, so it is not an option.
- azurerm `azurerm_function_app_flex_consumption` accepts `runtime_name = "custom"` and has
  `auth_settings_v2`.
- Entra ID has no Dynamic Client Registration. Each MCP client needs a pre-configured client ID.
  The `WEBSITE_AUTH_PRM_DEFAULT_WITH_SCOPES` app setting turns on protected resource metadata
  (`articles/app-service/configure-authentication-mcp.md`).
- `azure_storage_blob` 1.1.0 and `azure_identity` 1.0.0 are stable and MIT-licensed. Blob
  download options have `if_none_match`.

## Approach

Decisions made with the user:

| Topic | Decision |
|---|---|
| Terraform layout | `terraform/aws/` (moved from `terraform/`) and `terraform/azure/`. **Breaking.** |
| Azure skill sources | Bundled, or a tarball in Azure Blob Storage (new `BlobSource`) |
| Azure auth | Entra ID built-in auth (App Service Authentication) in front of the app |
| App auth on Azure | New `MCP_AUTH=bearer\|platform`, default `bearer`. `platform` skips the app token check. |
| Entra registration | Existing registration. Tenant ID, client ID and allowed client IDs are Terraform variables. |
| Package upload | Terraform creates the infrastructure. `deploy.sh azure` uploads with `az functionapp deployment source config-zip`. |
| Script interface | Cloud is the first argument: `build.sh aws\|azure`, `deploy.sh aws\|azure`. **Breaking.** |
| Binary | One binary with both the S3 and Blob SDKs, no Cargo features |

Rejected alternatives:

- Keep `terraform/` for AWS and add `terraform/azure/`: no breaking change, but asymmetric. The
  user chose the symmetric layout.
- Bearer token only, or bearer token plus function key: no per-user identity.
- Linux Consumption or Premium plan: Linux Consumption is retiring and self-hosted MCP needs Flex.
  Premium bills always-on instances.
- Terraform `zip_deploy_file`: it needs basic-auth publishing credentials turned on.
- Cargo features per cloud: smaller artifacts, but `cfg` branches and a larger test matrix.

Assumptions (please confirm or correct):

1. **`MCP_AUTH` contract.** Unset or `bearer` keeps today's behaviour: `MCP_BEARER_TOKEN` is
   required. `platform` with `MCP_BEARER_TOKEN` also set is a startup error, so nobody believes a
   token is checked when it is not. Any other value is a startup error. Platform mode logs a
   startup warning that the app trusts upstream auth.
2. **`AppConfig.bearer_token: BearerToken` becomes `AppConfig.auth: Auth`.** `Auth` is an enum:
   `Bearer(BearerToken)` or `Platform`. This changes the library's public Rust API. The only
   callers are `main.rs` and `tests/http.rs`, and the crate is `publish = false`.
3. **Blob env var.** `SKILLS_BLOB_URL=https://<account>.blob.core.windows.net/<container>/<blob>`.
   It reuses `SKILLS_REFRESH_SECS`, `SKILLS_REFRESH_WAIT_MS` and `SKILLS_FETCH_TIMEOUT_SECS`. The
   function unpacks the tarball to `/tmp/skills`. Setting both `SKILLS_S3_URI` and
   `SKILLS_BLOB_URL` is a startup error.
4. **Blob credentials.** The function's system-assigned managed identity
   (`ManagedIdentityCredential`). Blob mode is for Azure only. Local runs use bundled mode.
5. **Azure resources.** A resource group, a storage account (deployment container plus host
   storage), a Flex Consumption plan (`FC1`) and the function app (`runtime_name = "custom"`,
   `runtime_version = "1.0"`). Memory defaults to 512 MB, the smallest size and the closest to
   Lambda's 256 MB. The app uses a system-assigned identity with managed-identity storage access,
   so it holds no storage keys. Logs go to workspace-based Application Insights with 30-day
   retention, the Log Analytics minimum.
6. **Region.** Default `northeurope` (Ireland), the same location as the AWS default `eu-west-1`.
7. **Entra settings.** `auth_settings_v2` with `require_authentication = true`,
   `unauthenticated_action = "Return401"` and `excluded_paths = ["/healthz", "/version"]`, so
   those two stay open as on AWS. `allowed_applications` holds the client IDs in a variable.
   `WEBSITE_AUTH_PRM_DEFAULT_WITH_SCOPES` defaults to `api://<client_id>/user_impersonation`.
8. **Port.** `host.json` sets `"port": "8080"`, and Terraform sets the app setting `PORT=8080`,
   as on AWS. No code change.
9. **Package layout.** `dist/aws/` holds `bootstrap` and `skills/`. `dist/azure/` holds
   `skills-server`, `host.json` and `skills/`. The source `host.json` is checked in at
   `azure/host.json`. The Azure binary is built with `cargo lambda build --release --x86-64`,
   reusing the existing toolchain. Its old glibc baseline runs on newer glibc.
10. **Tools.** `az` comes from the host `PATH`, like `terraform`. It is not added to `shell.nix`.
11. **`MCP_ALLOWED_HOSTS`** defaults to `*` on Azure too. Flex default hostnames are known only
    after creation.
12. **ADRs.** "Yes" to this plan also approves three ADRs in
    `docs/documents/architecture/adr/`: (a) Azure Functions Flex Consumption custom handler as a
    second target, (b) `MCP_AUTH` platform mode with Entra built-in auth, which revises D4,
    (c) Azure Blob skill source, which extends D5.

## Impact

| Component | Impact | Files |
|---|---|---|
| Auth (library contract) | **`AppConfig.bearer_token` replaced by `AppConfig.auth` — breaking (internal callers only)** | `src/auth.rs`, `src/lib.rs` |
| Env var contract | New `MCP_AUTH`, `SKILLS_BLOB_URL`. `MCP_BEARER_TOKEN` is optional only in platform mode. | `src/main.rs` |
| Skill sources | New `BlobSource` behind `SkillSource`, reusing `install` | `src/source.rs`, `src/lib.rs` |
| Dependencies | New `azure_storage_blob`, `azure_identity` (MIT) | `Cargo.toml`, `Cargo.lock`, maybe `deny.toml` |
| Toolchain | Add `x86_64-unknown-linux-gnu` target | `rust-toolchain.toml` |
| AWS Terraform | **Moved to `terraform/aws/`. Local state path and `dist_dir` default change — breaking.** | `terraform/aws/*` |
| Azure Terraform | New root module | `terraform/azure/*` |
| Azure package | New `host.json` | `azure/host.json` |
| Scripts | **`build.sh` and `deploy.sh` take the cloud as the first argument — breaking.** `check-full.sh` validates both modules. | `scripts/*.sh` |
| Git ignore | Terraform paths per module, `dist/` subfolders | `.gitignore` |
| Docs | Both deployments, state migration, new env vars, C4 updates, 3 ADRs | `README.md`, `docs/ARCHITECTURE.md`, `agent-instructions/CODING_GUIDELINES.md`, `docs/documents/architecture/adr/*` |
| Tests | Auth-mode unit and integration tests, Blob URL unit tests, source-selection unit test | `src/auth.rs`, `src/source.rs`, `src/main.rs`, `tests/http.rs` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| An MCP client cannot log in with Entra: there is no DCR, so a pre-configured client ID is needed. Support differs per client (Claude Code, VS Code, Inspector). | Med | High | README documents the client ID setup and preauthorization. The system test uses MCP Inspector. Check Claude Code support before relying on it. |
| Self-hosted MCP on Functions is preview. Docs name Python, TS, C# and Java SDKs only, so Rust runs as a generic custom handler. | Med | Med | The handler is plain HTTP with nothing SDK-specific. The system test (AC-12) proves it. |
| Platform mode with the platform auth misconfigured leaves `/mcp` open. | Low | High | Terraform always sets `MCP_AUTH=platform` together with `require_authentication = true`, with no toggle. The AWS module never sets platform mode. Startup logs a warning. |
| First-deploy details are unverified: the exec bit in the zip, `SKILLS_DIR` under `/home/site/wwwroot`, `/tmp` writable, `PORT`, glibc. | Med | Med | `archive_file` with `output_file_mode = "0755"`. The system-test checklist covers each one. |
| Existing AWS users lose track of their deployment after the move. | High | Med | README migration steps: move `terraform.tfstate` into `terraform/aws/` and re-run `init`. Called out in the PR body. |
| Azure role assignments need Owner or User Access Administrator rights for the deployer. | Med | Med | Documented under prerequisites. |
| The Lambda zip and cold start grow with the Azure SDK. | High | Low | Accepted with the one-binary decision. Compare `dist/aws/bootstrap` size before and after in the PR. |
| `cargo deny` flags new licenses, advisories or duplicates. | Med | Low | Fix or allow on purpose in `deny.toml` with a reason. |
| This sandbox cannot reach `registry.terraform.io`, so `terraform init` cannot fetch providers here. | High | Low | Validate with providers from `releases.hashicorp.com` via `-plugin-dir`, or rely on CI. Say which one in the PR. |
| No Azure or AWS credentials here: AC-12 cannot run in this session. | High | Med | Report it as not run. The maintainer runs the README checklist. |

Dependencies:

- **Blocking:** none.
- **External:** an Azure subscription, an existing Entra app registration, `az` and `terraform` on
  the host, Flex Consumption in the chosen region.
- **Internal:** `deploy.sh` depends on the new `build.sh` interface and both Terraform modules.

## Acceptance criteria

### AC-1: Default auth is unchanged
**Given** a router built with `Auth::Bearer(token)`
**When** `POST /mcp` arrives without `Authorization`, with a wrong token, or with the right token
**Then** the answers are `401` with `WWW-Authenticate: Bearer`, `401`, and `200` respectively
(the existing `tests/http.rs` cases keep passing)

### AC-2: Bearer mode needs a token
**Given** `MCP_AUTH` is unset or `bearer`, and `MCP_BEARER_TOKEN` is unset or empty
**When** the auth config is parsed
**Then** it fails with `MCP_BEARER_TOKEN must be set to a non-empty value`

### AC-3: Platform mode serves without an app token
**Given** a router built with `Auth::Platform`
**When** `skills/list` is sent to `/mcp` with no `Authorization` header, and again with
`Authorization: Bearer <any string>`
**Then** both answer `200` with the bundled skill `hello`

### AC-4: Platform mode rejects a configured token
**Given** `MCP_AUTH=platform` and a non-empty `MCP_BEARER_TOKEN`
**When** the auth config is parsed
**Then** it fails, and the message names both `MCP_AUTH=platform` and `MCP_BEARER_TOKEN`

### AC-5: Unknown auth mode is rejected
**Given** `MCP_AUTH=oauth`
**When** the auth config is parsed
**Then** it fails, and the message names the allowed values `bearer` and `platform`

### AC-6: Blob URL is validated
**Given** `SKILLS_BLOB_URL`
**When** it is `https://acct.blob.core.windows.net/skills/skills.tar.gz`
**Then** it parses to account endpoint `https://acct.blob.core.windows.net/`, container `skills`
and blob `skills.tar.gz`
**And when** it is `http://acct.blob.core.windows.net/skills/x.tar.gz`,
`https://acct.blob.core.windows.net/skills`, `https://acct.blob.core.windows.net//x.tar.gz` or
`s3://b/k`
**Then** parsing fails, and the message shows
`https://<account>.blob.core.windows.net/<container>/<blob>`

### AC-7: One remote source at most
**Given** the skills env vars
**When** both `SKILLS_S3_URI` and `SKILLS_BLOB_URL` are set
**Then** source selection fails, and the message names both variables
**And when** only one is set, that source is selected; when neither is set, bundled mode is
selected

### AC-8: Terraform modules validate in the new layout
**Given** the repository after the change
**When** `scripts/check-full.sh` runs
**Then** `terraform fmt -check -recursive terraform`,
`terraform -chdir=terraform/aws validate` and `terraform -chdir=terraform/azure validate` all
pass, and `terraform/` itself contains no `.tf` file

### AC-9: build.sh selects the cloud
**Given** `scripts/build.sh`
**When** it runs with `aws`
**Then** `dist/aws/bootstrap` is an aarch64 ELF and `dist/aws/skills/hello/SKILL.md` exists
**And when** it runs with `azure`
**Then** `dist/azure/skills-server` is an x86-64 ELF, and `dist/azure/host.json` and
`dist/azure/skills/hello/SKILL.md` exist
**And when** `--no-skills` follows the cloud, no `skills/` directory is produced
**And when** the cloud is missing or unknown, it exits `2` and prints the usage

### AC-10: deploy.sh selects the cloud
**Given** `scripts/deploy.sh`
**When** the cloud argument is missing or unknown
**Then** it exits `2` and prints the usage, before it builds or applies anything

### AC-11: Azure host.json routes MCP to the handler
**Given** `azure/host.json`
**When** it is read
**Then** it has `"configurationProfile": "mcp-custom-handler"`,
`"defaultExecutablePath": "skills-server"`, `"port": "8080"` and
`"DefaultAuthorizationLevel": "anonymous"`

### AC-12: Azure deployment works end to end (system, manual)
**Given** `scripts/deploy.sh azure` applied with a valid Entra registration
**When** the README § Test the Azure deployment checklist runs
**Then** `GET /healthz` returns `ok` and `GET /version` returns the git SHA, both without a token.
`POST /mcp` without a token returns `401` from the platform. With an Entra access token for the
configured scope, `skills/list` returns `200`. In Blob mode, an uploaded tarball shows up in
`skills/list` once `SKILLS_REFRESH_SECS` has passed.

## Tasks

- [x] T1 — Add `Auth` to `src/auth.rs` (`Bearer(BearerToken)` | `Platform`) with
  `Auth::parse(mode: Option<&str>, token: Option<String>) -> anyhow::Result<Auth>`. Replace
  `AppConfig.bearer_token` with `AppConfig.auth`. `build_router` adds `require_bearer` only for
  `Bearer`. `main.rs` reads `MCP_AUTH` and logs a warning in platform mode. Satisfies AC-1 to AC-5.
- [x] T2 — Add `BlobSource` to `src/source.rs` and re-export it from `lib.rs`.
  `BlobSource::new(url, root, timeout)` parses the URL and builds a `BlobClient` with
  `ManagedIdentityCredential`. `fetch(etag)` does a conditional download (`if_none_match`):
  a `304` returns `Ok(None)`, otherwise it calls `install`. Add the dependencies. Satisfies AC-6.
- [x] T3 — `main.rs`: a pure source-selection function (bundled, S3 or Blob) with a unit test.
  Blob mode builds the same `Refresher` as S3. Depends on T2. Satisfies AC-7.
- [x] T4 — `git mv terraform/*.tf terraform/terraform.tfvars.example terraform/aws/`. Change the
  `dist_dir` default to `../../dist/aws`. Update `.gitignore`. `check-full.sh` runs fmt once and
  init/validate per module. Satisfies AC-8 (AWS part).
- [x] T5 — Add `azure/host.json`. Add the x86_64 target to `rust-toolchain.toml`. Change
  `build.sh` to `aws|azure [--no-skills]` and `deploy.sh` to `aws|azure [--no-skills]
  [terraform args]`. `deploy.sh azure` runs apply, then `az functionapp deployment source
  config-zip` with the Terraform-built zip, then curls `/version`. Depends on T4. Satisfies AC-9,
  AC-10, AC-11.
- [x] T6 — Add `terraform/azure/` (`versions.tf`, `variables.tf`, `main.tf`, `outputs.tf`,
  `terraform.tfvars.example`) with the resources listed in assumptions 5 to 8. `skills_source` is
  `bundled` or `blob`. Blob mode adds a `skills` container, blob versioning and `Storage Blob Data
  Reader` on that container for the app identity. Outputs: `function_url`, `mcp_endpoint`,
  `resource_group`, `function_app_name`, `package_zip`, `skills_blob_url`. Depends on T5.
  Satisfies AC-8 (Azure part), and AC-12 once deployed.
- [x] T7 — Docs: README (AWS and Azure sections, state migration, `MCP_AUTH` and
  `SKILLS_BLOB_URL` rows, Blob publish command, Entra client setup, Azure test checklist),
  `docs/ARCHITECTURE.md` (overview, context, containers, deployment, stack, security, decisions,
  risks), `CODING_GUIDELINES.md` (stack), the 3 ADRs. Depends on T1 to T6.
- [x] T8 — Gates: `nix-shell --run scripts/check-full.sh`, `scripts/build.sh aws` and
  `scripts/build.sh azure`, `git diff --stat` reviewed. Depends on T1 to T7.

## Implementation status (2026-11-30)

| AC | Status | Evidence |
|---|---|---|
| AC-1 | Passed | Existing `tests/http.rs` auth tests, now built with `Auth::Bearer` |
| AC-2 | Passed | `auth::tests::bearer_mode_requires_a_token` |
| AC-3 | Passed | `tests/http.rs::platform_mode_serves_mcp_without_an_app_token` |
| AC-4 | Passed | `auth::tests::platform_mode_rejects_a_configured_token` |
| AC-5 | Passed | `auth::tests::unknown_auth_mode_is_rejected` |
| AC-6 | Passed | `source::tests::blob_location_splits_a_blob_url`, `blob_location_rejects_other_urls` |
| AC-7 | Passed | `main.rs` `tests::at_most_one_remote_source`, `selects_the_configured_source` |
| AC-8 | Passed | `scripts/check-full.sh` (Terraform from a local provider mirror, see `docs/facts/cloud-sessions/`) |
| AC-9 | Passed | `scripts/build.sh aws` produced an aarch64 ELF; `scripts/build.sh azure` an x86-64 ELF, `host.json` and `skills/`; usage errors exit 2 |
| AC-10 | Passed | `scripts/deploy.sh` with no, unknown or misplaced cloud argument exits 2 before building |
| AC-11 | Passed | `tests/azure_host.rs` |
| AC-12 | Not run | No Azure credentials in the session; `cdn.functions.azure.com` (Core Tools) is blocked, so the Functions host could not run locally |

Additional checks, not committed: `terraform test` with a mocked `azurerm` provider applied the
Azure module in bundled and Blob mode and rejected an empty `entra_allowed_client_ids`. The zip
from `archive_file` keeps mode `0755`. The x86-64 binary needs glibc 2.30 or later. Locally, the
Azure binary in platform mode answered `/mcp` without a token and printed the expected startup
errors.

Deviation: none from the tasks. Additions: the Blob URL check also refuses a query string (a SAS
token would reach the logs), and the lockfile bumps yanked `sha2` 0.11.2 to 0.11.3, which failed
`cargo deny` on `main` too.

## Out of scope

- Blob mode on AWS, and S3 mode on Azure.
- Creating the Entra app registration with Terraform (`azuread` provider).
- Per-tool or per-skill authorization from Entra claims. `?skills=` stays a view filter.
- A CI deploy pipeline for either cloud.
- Custom domains, VNet integration, always-ready instances and `functionTimeout` tuning on Azure.
- Automatic migration of existing AWS Terraform state (the README documents the manual steps).
- Container-image deployment on Flex Consumption.

## ADR drafts (pending approval)

The `lab-architecture-decision-records` skill requires explicit approval of each draft before it
is written. Once approved, these become `docs/documents/architecture/adr/0001-…` to `0003-…` with
an index `README.md`. Deciders: repository owner, with Claude Code.

### ADR-0001: Deploy to Azure Functions Flex Consumption as a custom handler

**Date**: 2026-11-30
**Status**: proposed

**Context.** The server runs only on AWS Lambda. A second target on Azure is wanted. Microsoft
hosts self-hosted MCP servers as custom handlers, and only on the Flex Consumption plan (public
preview). Linux Consumption retires on 2028-09-30. Premium bills always-on instances.

**Decision.** Deploy the same binary to an Azure Functions Flex Consumption app (`FC1`, Linux,
x86-64) as a custom handler. `azure/host.json` uses the `mcp-custom-handler` profile on port
8080. Terraform lives in `terraform/azure/`, and the AWS module moves to `terraform/aws/`.
`scripts/build.sh` and `scripts/deploy.sh` take the cloud as their first argument. One binary
holds both the S3 and Blob SDKs.

**Alternatives.** Azure Container Apps: a full reverse proxy, but it is not Azure Functions, as
asked. Linux Consumption: retiring. Premium: always-on cost. Cargo features per cloud: smaller
artifacts, but `cfg` branches and a larger test matrix.

**Consequences.** One codebase serves both clouds with no runtime branches beyond configuration.
The Terraform move breaks existing local state paths, and the script change breaks existing
invocations. The README has migration steps. The Lambda zip grows with the Azure SDK. Self-hosted
MCP on Functions is preview, so platform behaviour may change.

### ADR-0002: Let a platform authenticate /mcp with MCP_AUTH=platform (revises D4)

**Date**: 2026-11-30
**Status**: proposed

**Context.** On Azure, Microsoft Entra ID built-in authentication (App Service Authentication)
validates a JWT in `Authorization: Bearer`. The app's static-token check reads the same header,
so it would reject every Entra request. Entra gives per-user identity, which the static token
lacks (R2).

**Decision.** Add `MCP_AUTH=bearer|platform`, default `bearer`. In `platform` mode, the app skips
its token check and trusts the platform in front. Starting in `platform` mode with
`MCP_BEARER_TOKEN` set is an error. Terraform for Azure always sets `MCP_AUTH=platform` together
with `auth_settings_v2` `require_authentication = true` and `Return401`, with no toggle. It uses
an existing Entra app registration and an allow-list of client IDs.

**Alternatives.** Entra plus a static token in a second header: defense in depth, but every client
needs an OAuth login and a secret. Bearer token or function keys only: no per-user identity.
Terraform-managed app registration (`azuread`): needs Entra write rights for the deployer.

**Consequences.** Azure clients get per-user Entra identity. `MCP_BEARER_TOKEN` is no longer
always required, which is a contract change. If the platform auth is misconfigured, `/mcp` is
open; the coupled Terraform settings and a startup warning mitigate this. Entra has no Dynamic
Client Registration, so every MCP client needs a pre-configured client ID, and client support
varies.

### ADR-0003: Fetch skills from Azure Blob Storage with the managed identity (extends D5)

**Date**: 2026-11-30
**Status**: proposed

**Context.** S3 mode changes skills without a redeploy on AWS. Azure needs the same. Reading S3
from Azure would need AWS credentials in Azure app settings.

**Decision.** Add `BlobSource`, a second `SkillSource`. It reads `SKILLS_BLOB_URL` with the
function's system-assigned managed identity. It does a conditional download (`If-None-Match`) and
reuses the safe `install` and the request-driven `Refresher`. Terraform creates a separate
versioned storage account (shared keys disabled) and grants `Storage Blob Data Reader` on the
skills container only.

**Alternatives.** Bundled only on Azure: simpler, but every skill change needs a redeploy. S3 from
Azure: cross-cloud credentials. Raw REST with a hand-written token fetch: fewer crates, but it
re-implements token caching that `azure_identity` provides.

**Consequences.** Azure gets the same freshness and rollback (blob versions) as S3 mode. Blob mode
works only on Azure. Setting both remote sources is a startup error. New dependencies:
`azure_storage_blob`, `azure_identity`, `azure_core`.
