# skills-server Architecture

C4 description of the skills-server. Read it before you change structure, boundaries or
contracts. Update the affected sections in the same pull request as the change.

## Table of Contents

1. [Overview](#1-overview)
2. [Level 1 — System Context](#2-level-1--system-context)
3. [Level 2 — Containers](#3-level-2--containers)
4. [Deployment](#4-deployment)
5. [Technology Stack](#5-technology-stack)
6. [Cross-Cutting Concerns](#6-cross-cutting-concerns)
7. [Key Decisions (ADRs)](#7-key-decisions-adrs)
8. [Risks and Technical Debt](#8-risks-and-technical-debt)

# 1. Overview

## 1.1 Purpose

The skills-server is an MCP server that serves a folder of Agent Skills (SEP-2640) over
Streamable HTTP. Each `skills/<name>/SKILL.md` folder is one skill. Every file in the folder is
a `skill://<name>/<path>` resource.

The server has two deployment targets. Both run the same code; `scripts/build.sh` builds it per
target.

- **AWS Lambda:** a Function URL exposes the server, and a static bearer token protects it.
- **Azure Functions:** the Flex Consumption plan runs the server as a custom handler. Microsoft
  Entra ID built-in authentication protects it, and the app runs with `MCP_AUTH=platform`.

The skills come from one of three sources:

- **Bundled** (default): the skills are in the deployment zip. A change needs a redeploy.
- **S3** (AWS): the function downloads a `skills.tar.gz` from S3. Warm functions refresh it without
  a redeploy.
- **Azure Blob Storage** (Azure): the function downloads a `skills.tar.gz` from a blob with its
  managed identity. Warm functions refresh it without a redeploy.

## 1.2 Key Quality Attributes

| Attribute | Target |
|---|---|
| Performance | There is no latency target, but since we run on lambda, the smallest latency possible make us save money |
| Availability | 99% |
| Scalability | Stateless, unbounded |
| Security | AWS: bearer token on `/mcp`, compared in constant time. HTTPS through the Function URL. Least-privilege IAM role. Azure: Entra ID built-in authentication on `/mcp`, with per-user identity. HTTPS only. Managed identity with least-privilege storage roles and no storage keys. <!-- TODO(owner): confirm whether more is required (e.g. per-client identity). --> |
| Freshness (S3 or Blob mode) | The first authenticated `/mcp` request at least `SKILLS_REFRESH_SECS` (default 60 s) after the last check starts a refresh. That request sees the new skills if the refresh ends within `SKILLS_REFRESH_WAIT_MS`; later requests see them otherwise. |

## 1.3 Constraints

- **Stateless protocol.** MCP protocol `2026-07-28` has no `initialize` and no sessions. Each
  request can land on a new Lambda or Azure Functions instance, so the server must keep no
  per-client state. Self-hosted MCP servers on Azure Functions must be stateless too.
- **Buffered responses.** The Function URL uses `BUFFERED` invoke mode. The server answers with
  plain JSON, not SSE streams, on both targets.
- **No background timers.** Lambda freezes an idle instance. Work happens only during a
  request. The refresh is request-driven on Azure too.
- **Writable disk is `/tmp` only.** S3 and Blob mode unpack skills to `/tmp/skills`. On Azure,
  `/tmp` being writable is not verified yet.
- **Function URL host is unknown before creation.** The function cannot reference its own
  hostname in its environment, so the Terraform variable `allowed_hosts` defaults to `*`. The code default is loopback.
  The Azure default hostname is also known only after creation, so `allowed_hosts` defaults to
  `*` there too.
- **Runtime (AWS):** `provided.al2023`, arm64, 256 MB, 10 s timeout (Terraform defaults).
- **Runtime (Azure):** Flex Consumption plan (`FC1`), Linux only, x86-64, custom handler runtime
  `1.0`. Instance memory is 512 MB by default (512, 2048 or 4096 MB). Self-hosted MCP servers
  on Azure Functions must use streamable HTTP and run on Flex Consumption. This is public
  preview. Linux Consumption retires on 2028-09-30, so it is not an option.
- **Custom handler (Azure).** `azure/host.json` uses the `mcp-custom-handler` profile. It routes
  every path (`{*route}`, `routePrefix` `""`) to `skills-server` on port 8080. So the app must
  listen on `PORT=8080`.
- **Development and builds use Nix** (`shell.nix`, loaded by `nix-shell` or direnv `.envrc`) to get a pinned toolchain. `scripts/build.sh` always runs in it.

# 2. Level 1 — System Context

```mermaid
flowchart LR
    client["MCP client<br/>(Claude Code, MCP Inspector, ...)"]
    maint["Maintainer<br/>(builds, deploys, publishes skills)"]
    server["skills-server<br/>(MCP server on AWS Lambda<br/>or Azure Functions)"]
    entra["Microsoft Entra ID<br/>(Azure only)"]
    s3[("Amazon S3<br/>skills bucket<br/>(S3 mode only)")]
    blob[("Azure Blob Storage<br/>skills container<br/>(Blob mode only)")]
    cw["Amazon CloudWatch Logs"]
    ai["Application Insights<br/>(Azure only)"]
    ci["Skills repo CI<br/>(optional publisher)"]

    client -- "MCP over HTTPS + Bearer token (AWS)<br/>or Entra access token (Azure)" --> server
    client -- "sign in, get access token" --> entra
    server -- "validate token<br/>(App Service Authentication)" --> entra
    maint -- "terraform apply, az zip upload, curl /version" --> server
    maint -- "upload skills.tar.gz" --> s3
    maint -- "upload skills.tar.gz" --> blob
    ci -- "upload skills.tar.gz" --> s3
    ci -- "upload skills.tar.gz" --> blob
    server -- "GetObject (If-None-Match)" --> s3
    server -- "download (If-None-Match)<br/>managed identity" --> blob
    server -- "logs" --> cw
    server -- "logs" --> ai
```

## 2.1 Actors and External Systems

| Name | Type | Description |
|---|---|---|
| MCP client | System | Any client that speaks MCP Streamable HTTP at protocol `2026-07-28`, for example Claude Code (README § Use it from a project). It sends the bearer token (AWS) or an Entra access token (Azure, README § Connect an MCP client) and can narrow the skills with `?skills=`. |
| Maintainer | Person | Builds the artifact, runs Terraform, uploads the Azure package, rotates the AWS token and publishes skills. |
| Skills repo CI | System | Optional. A pipeline in a separate skills repo that uploads the tarball to S3 or Blob Storage (README example uses GitHub Actions for S3). |
| Amazon S3 | System | Holds the versioned skills tarball in S3 mode. |
| Amazon CloudWatch Logs | System | Receives the Lambda function logs (14-day retention). |
| Microsoft Entra ID | System | Azure only. Issues access tokens for the server's existing app registration. App Service Authentication on the function app validates them. Entra ID has no Dynamic Client Registration, so each MCP client needs a pre-configured client ID. |
| Azure Blob Storage | System | Holds the versioned skills tarball in Blob mode. The function reads it with its managed identity. |
| Application Insights | System | Receives the Azure function logs (workspace-based, Log Analytics with 30-day retention). |

# 3. Level 2 — Containers

**AWS**

```mermaid
flowchart LR
    client["MCP client"]
    subgraph aws["AWS account"]
        url["Lambda Function URL<br/>auth NONE, BUFFERED"]
        subgraph fn["Lambda function (provided.al2023, arm64)"]
            lwa["LWA extension<br/>(layer)"]
            app["bootstrap<br/>axum + rmcp on :8080"]
            tmp[("/tmp/skills<br/>(S3 mode)")]
            task[("/var/task/skills<br/>(bundled mode)")]
        end
        s3[("S3 bucket<br/>skills.tar.gz, versioned")]
        logs["CloudWatch log group"]
    end

    client -- "HTTPS" --> url
    url --> lwa
    lwa -- "HTTP :8080<br/>readiness: GET /healthz" --> app
    app -- "load at cold start" --> task
    app -- "GetObject" --> s3
    app -- "unpack" --> tmp
    app -- "JSON logs on stdout" --> logs
```

**Azure**

```mermaid
flowchart LR
    client["MCP client"]
    entra["Microsoft Entra ID"]
    subgraph az["Azure resource group"]
        subgraph fa["Function app (Flex Consumption FC1, Linux x86-64)"]
            easyauth["App Service Authentication<br/>Entra ID, Return401<br/>/healthz, /version excluded"]
            host["Functions host<br/>mcp-custom-handler profile"]
            app["skills-server<br/>axum + rmcp on :8080<br/>MCP_AUTH=platform"]
            tmp[("/tmp/skills<br/>(Blob mode)")]
            www[("/home/site/wwwroot/skills<br/>(bundled mode)")]
        end
        hoststore[("Host storage account<br/>deployment container")]
        skillstore[("Skills storage account<br/>skills.tar.gz, versioned<br/>(Blob mode)")]
        ai["Application Insights<br/>+ Log Analytics"]
    end

    client -- "sign in" --> entra
    client -- "HTTPS + Entra access token" --> easyauth
    easyauth --> host
    host -- "HTTP :8080, all routes" --> app
    app -- "load at cold start" --> www
    app -- "download (If-None-Match)<br/>managed identity" --> skillstore
    app -- "unpack" --> tmp
    host -- "package, host state<br/>managed identity" --> hoststore
    app -- "JSON logs on stdout" --> ai
```

## 3.1 Container Inventory

| Container | Technology | Responsibility |
|---|---|---|
| Function URL | AWS Lambda Function URL (`NONE`, `BUFFERED`) | Public HTTPS endpoint. No AWS auth; the app checks the token. |
| LWA extension | AWS Lambda Web Adapter, arm64 layer (version set in `lwa_layer_version`) | Turns Lambda invocations into HTTP requests to the app on port 8080. Waits for `/healthz` before it sends traffic. |
| bootstrap | Rust, axum 0.8, rmcp 3.12 | The MCP server. Routes: `GET /healthz` (open), `GET /version` (open, build git SHA), `POST /mcp` (bearer token). Holds the skills catalog in memory. |
| Skills bucket | Amazon S3, versioning on, public access blocked | Stores `skills.tar.gz` in S3 mode. Created only when `skills_source = "s3"`. |
| Log group | CloudWatch Logs | `/aws/lambda/<function_name>`, 14-day retention. |
| App Service Authentication | Azure App Service built-in authentication (`auth_settings_v2`), Microsoft Entra ID provider | Rejects `/mcp` requests without a valid Entra access token with `401`. Accepts the audiences `<client_id>` and `api://<client_id>`, and only the client IDs in `entra_allowed_client_ids`. `/healthz` and `/version` are excluded. Always on. |
| Functions host | Azure Functions host, Flex Consumption `FC1`, custom handler runtime `1.0`, `azure/host.json` | Starts `skills-server` and proxies every route to it on port 8080 (`mcp-custom-handler` profile). Function auth level is `anonymous`; Entra ID is the gate. |
| skills-server | Rust, axum 0.8, rmcp 3.12 (same code as `bootstrap`, built for x86-64) | The MCP server with `MCP_AUTH=platform`. Same routes as `bootstrap`, but `/mcp` has no app token check. |
| Host storage account | Azure Storage, shared keys disabled, TLS 1.2 | Holds the deployment package (`deployment` container) and the Functions host state. The app identity has `Storage Blob Data Owner` on it. |
| Skills storage account | Azure Storage, versioning on, shared keys disabled | Stores `skills.tar.gz` in the `skills` container in Blob mode. Created only when `skills_source = "blob"`. The app identity has `Storage Blob Data Reader` on the container. |
| Application Insights | Workspace-based Application Insights, Log Analytics workspace | Function logs, 30-day retention. |

## 3.2 Inter-Container Communication

| From | To | Protocol | Purpose |
|---|---|---|---|
| MCP client | Function URL | HTTPS, JSON-RPC (MCP Streamable HTTP) | `skills/list`, `skills/get`, `resources/list`, `resources/read`, `resources/directory/read` |
| Function URL | LWA → bootstrap | Lambda invoke, then HTTP on `localhost:8080` | Request forwarding |
| bootstrap | S3 | HTTPS, `GetObject` with `If-None-Match` | Cold-start download; conditional refresh (unchanged tarball costs one `304`) |
| bootstrap | CloudWatch Logs | stdout | JSON logs (`tracing`) |
| MCP client | Microsoft Entra ID | OAuth 2.0 with a pre-configured client ID | Get an access token for the `entra_scopes` scope |
| MCP client | App Service Authentication | HTTPS, JSON-RPC (MCP Streamable HTTP), Entra access token | The same MCP methods as on AWS |
| App Service Authentication | Functions host → skills-server | HTTP on port 8080 (custom handler proxy) | Request forwarding after token validation |
| skills-server | Skills storage account | HTTPS, Blob download with `If-None-Match`, managed identity | Cold-start download; conditional refresh (unchanged tarball costs one `304`) |
| Functions host | Host storage account | HTTPS, managed identity (`AzureWebJobsStorage__accountName`) | Deployment package, host state |
| skills-server | Application Insights | stdout | JSON logs (`tracing`). Not verified yet. |

## 3.3 Level 3 — Code Structure

The crate is a library plus a thin binary. Integration tests build the same router the
Lambda and the Azure function app run.

| Module | Responsibility | Boundaries |
|---|---|---|
| `src/main.rs` | Reads env vars, parses the auth mode (`Auth::parse`), picks bundled, S3 or Blob mode (`skills_from`), fetches a remote source once and builds its refresher (`load_remote`), loads the catalog once, serves on `0.0.0.0:$PORT`, handles SIGTERM/Ctrl-C. | The only place that reads env vars, except AWS region and credentials, which `S3Source::new` resolves through `aws_config`. The managed identity endpoint is the other exception: `ManagedIdentityCredential` in `BlobSource::new` resolves it. No request logic. |
| `src/lib.rs` | `SkillServer` (rmcp `ServerHandler`), `build_router` (routes, transport config, middleware), `Refresher` (request-driven S3 or Blob refresh), `AllowedHosts`, `AppConfig` (holds `Auth`), `GIT_SHA`. Re-exports `Auth`, `BearerToken`, `BlobSource`, `BoxFuture`, `S3Source` and `SkillSource`. | Owns the HTTP and MCP contract. Depends on `auth`, `filter` and `source`, which are private modules. |
| `src/auth.rs` | `Auth` enum: `Bearer(BearerToken)` or `Platform`. `Auth::parse` takes the `MCP_AUTH` and `MCP_BEARER_TOKEN` values. It refuses a missing token in bearer mode, a token in platform mode, and an unknown mode. `BearerToken` newtype (non-empty, `Debug` prints `[REDACTED]`) and the `require_bearer` middleware (constant-time compare), used only in bearer mode. | Knows nothing about MCP or skills. |
| `src/filter.rs` | `SkillFilter` parses `?skills=` globs (`!` excludes). `Visible` decides which skills and URIs a request may see. Invalid pattern → `-32602`. | Pure logic, no I/O. Narrows visibility only; it is not access control. |
| `src/source.rs` | `SkillSource` trait, `S3Source` and `BlobSource`. Each downloads the tarball conditionally (`If-None-Match`) and unpacks it safely into a staging dir, then swaps it in for the root. `BlobSource` accepts only `https://<account>.blob.core.windows.net/<container>/<blob>` with no query string or fragment, and authenticates with the system-assigned managed identity. | Extension point for new skill sources: implement `SkillSource` (`root`, `fetch(etag)`). Knows nothing about MCP. |
| `tests/http.rs` | Starts the real router on a random port. Checks open routes, auth in bearer and platform mode, `skills/list`, `resources/read` and the filter. | Uses the public library API only. |
| `tests/azure_host.rs` | Reads `azure/host.json` and checks the custom handler settings: profile, executable name, port and anonymous auth level. | No network, no server. |

Middleware order on `/mcp`: `require_bearer` runs first (bearer mode only), then `refresh` (S3 or Blob mode with `SKILLS_REFRESH_SECS` > 0), then
the rmcp `StreamableHttpService`. In bearer mode, unauthenticated requests never trigger S3 or Blob calls.
In platform mode the app adds no token check, so `refresh` runs on every request that reaches the
app. On Azure, App Service Authentication has already rejected unauthenticated `/mcp` requests.

Invariants:

- The catalog (`rmcp::SkillCatalog`) is an in-memory snapshot of every file's bytes. A reload
  swaps the whole snapshot. Requests never read skill files from disk.
- A skill's `name` frontmatter must equal its folder name, otherwise rmcp rejects the skill.
- The transport is stateless: `NeverSessionManager`, `json_response = true`, no SSE keep-alive.
- At most one refresh runs at a time. Its start time is stamped before it runs, so a failing
  source is retried once per interval, not once per request.
- A failed refresh (S3 or Blob error, timeout, bad archive) keeps the old catalog.
- At most one remote source: setting both `SKILLS_S3_URI` and `SKILLS_BLOB_URL` stops the server
  at startup.
- `MCP_AUTH=platform` never runs with a non-empty `MCP_BEARER_TOKEN`: the server refuses to start,
  so nobody believes the token is still checked.

# 4. Deployment

```mermaid
flowchart TB
    subgraph dev["Maintainer workstation"]
        build["scripts/build.sh aws or azure<br/>(nix-shell, cargo lambda --arm64 or --x86-64)"]
        distaws[("dist/aws/<br/>bootstrap, skills/")]
        distaz[("dist/azure/<br/>skills-server, host.json, skills/")]
        tfaws["terraform/aws/<br/>local state"]
        tfaz["terraform/azure/<br/>local state"]
        azcli["az CLI<br/>config-zip upload"]
        build --> distaws --> tfaws
        build --> distaz --> tfaz
        tfaz -- "package_zip" --> azcli
    end
    subgraph region["AWS region (default eu-west-1)"]
        fn["Lambda function + LWA layer"]
        furl["Function URL"]
        role["IAM role"]
        bucket[("Skills bucket<br/>(S3 mode)")]
        lg["Log group"]
    end
    subgraph azregion["Azure region (default northeurope)"]
        fa["Function app (Flex Consumption FC1)<br/>+ Entra ID built-in auth"]
        hst[("Host storage account<br/>deployment container")]
        sk[("Skills storage account<br/>(Blob mode)")]
        ai["Application Insights<br/>+ Log Analytics"]
    end
    tfaws -- "archive_file zip + apply" --> fn
    tfaws --> furl
    tfaws --> role
    tfaws --> bucket
    tfaws --> lg
    tfaz -- "apply" --> fa
    tfaz --> hst
    tfaz --> sk
    tfaz --> ai
    azcli -- "zip deploy" --> fa
```

| Environment / Node | Containers Deployed | Notes |
|---|---|---|
| Maintainer workstation | Build toolchain, Terraform, Azure CLI (`az`) | `scripts/deploy.sh aws\|azure` runs `build.sh <cloud>`, then `terraform -chdir=terraform/<cloud> apply`. For Azure it then uploads the zip with `az functionapp deployment source config-zip`. Then it prints `/version`. It never uploads skills. `terraform` and `az` come from the host `PATH`, not from `shell.nix`. <!-- TODO(owner): no deploy pipeline exists in this repo (CI only runs the checks); confirm whether deploys stay manual. --> |
| AWS Lambda (one function, default name `skills-server`) | LWA layer, `bootstrap`, bundled `skills/` (bundled mode) | Zip built from `dist/aws/`. `source_code_hash` redeploys on any binary or skill change. |
| Lambda Function URL | — | `authorization_type = NONE`, plus the two resource-policy statements a public URL needs (`lambda:InvokeFunctionUrl`, `lambda:InvokeFunction` via URL). |
| S3 (S3 mode) | Skills tarball | Private, versioned. Rollback = restore an older object version. Publish once after the first apply, or cold starts fail. |
| Azure function app (Flex Consumption `FC1`, name `<name>-<random suffix>`, default region `northeurope`) | Functions host, `skills-server`, `host.json`, bundled `skills/` (bundled mode) | Zip built from `dist/azure/` by `archive_file` (file mode `0755`) into `terraform/azure/build/<name>.zip`. Terraform does not upload it; `deploy.sh azure` does. System-assigned identity, HTTPS only, basic-auth publishing disabled. |
| App Service Authentication | — | Always on, with no toggle, because `MCP_AUTH=platform` relies on it. Entra ID provider, `Return401`, `/healthz` and `/version` excluded. Uses an existing app registration; Terraform does not create it. |
| Host storage account | Deployment package, host state | Shared keys disabled. The app reaches it with its identity (`AzureWebJobsStorage__accountName`). |
| Skills storage account (Blob mode) | Skills tarball | Private, versioned, shared keys disabled. Rollback = restore an older blob version. Publish once after the first apply, or cold starts fail. |
| Application Insights + Log Analytics | — | Workspace-based Application Insights, 30-day retention. |

# 5. Technology Stack

- **Language:** Rust, edition 2024, stable toolchain (`rust-toolchain.toml`, targets
  `aarch64-unknown-linux-gnu` for Lambda and `x86_64-unknown-linux-gnu` for Azure).
- **MCP:** rmcp 3.12 (`server`, `skills-fs`, `transport-streamable-http-server`).
- **HTTP:** axum 0.8, tokio.
- **Auth:** `subtle` (constant-time token compare).
- **Filter:** `globset`.
- **S3:** `aws-config`, `aws-sdk-s3`; `flate2` + `tar` to unpack.
- **Azure Blob:** `azure_storage_blob` 1.1, `azure_identity` 1.0 (`ManagedIdentityCredential`),
  `azure_core` 1.1. One binary holds both the S3 and the Blob SDK.
- **Logging:** `tracing`, `tracing-subscriber` (JSON).
- **Tests:** `cargo test`, `reqwest`, `tempfile`.
- **Build:** Nix (`shell.nix`, pinned nixpkgs; `.envrc` for direnv), cargo-lambda, Zig.
- **Dependency gates:** cargo-deny (`deny.toml`), cargo-machete, both from `shell.nix`.
- **Infrastructure:** Terraform ≥ 1.6. `terraform/aws/`: providers `aws ~> 6.0`, `archive ~> 2.4`,
  `random ~> 3.6`. `terraform/azure/`: providers `azurerm ~> 4.0`, `archive ~> 2.4`,
  `random ~> 3.6`.
- **Deploy tools:** `terraform` and, for Azure, the Azure CLI (`az`), both from the host `PATH`.
- **Runtime:** AWS Lambda `provided.al2023` arm64, AWS Lambda Web Adapter layer. Azure Functions
  Flex Consumption (`FC1`, Linux, x86-64), custom handler runtime `1.0`, `mcp-custom-handler`
  profile.

# 6. Cross-Cutting Concerns

## 6.1 Security

- **Authentication (AWS, bearer mode):** `/mcp` requires `Authorization: Bearer <token>`. The compare is constant
  time. A failure returns `401` with `WWW-Authenticate: Bearer`. `/healthz` and `/version` are
  open.
- **Authentication (Azure, platform mode):** App Service Authentication with Microsoft Entra ID
  authenticates every request before it reaches the app. Without a valid token, `/mcp` gets
  `401` from the platform (`Return401`). Tokens must have the audience `<client_id>` or
  `api://<client_id>` and come from a client ID in `entra_allowed_client_ids`. `/healthz` and
  `/version` are excluded and stay open. The app runs with `MCP_AUTH=platform` and checks no
  token.
- **Auth mode guard:** Terraform always sets `MCP_AUTH=platform` together with
  `require_authentication = true`, with no toggle. The AWS module never sets platform mode.
  `MCP_AUTH=platform` with a non-empty `MCP_BEARER_TOKEN` stops the server, and so does an
  unknown mode. Platform mode logs a warning at startup.
- **Token lifecycle (AWS):** Terraform generates a random 48-character token (`random_password`) and
  passes it as `MCP_BEARER_TOKEN`. In bearer mode the server refuses to start without it. Rotate with
  `terraform -chdir=terraform/aws apply -replace=random_password.bearer`. Clients should read it from an env var
  (see README § Use it from a project), so config files hold no secret.
- **Authorization:** none per client. Any caller that passes authentication sees every skill.
  On Azure, Entra ID limits which client applications may call (`allowed_applications`).
  `?skills=` only narrows the view.
- **DNS rebinding:** rmcp checks the `Host` header against `MCP_ALLOWED_HOSTS`. Default on
  Lambda and on Azure is `*`; on Lambda it can be pinned to the Function URL host after the first apply.
- **IAM:** the role has only `AWSLambdaBasicExecutionRole`. S3 mode adds `s3:GetObject` on the
  single tarball key.
- **Azure identity:** the function app has a system-assigned managed identity and holds no
  storage keys. It has `Storage Blob Data Owner` on the host storage account. Blob mode adds
  `Storage Blob Data Reader` on the `skills` container only. Terraform creates these role
  assignments, so the deployer needs Owner or User Access Administrator rights.
- **Azure storage:** both storage accounts disable shared keys, require TLS 1.2 and allow no
  public blobs. Basic-auth publishing is disabled; deploys authenticate with `az login`.
- **Blob URL:** `SKILLS_BLOB_URL` refuses a query string, so a SAS token cannot end up in the logs.
- **Archive safety:** only regular files and directories are unpacked. Symlinks, hardlinks and
  paths that escape the root are skipped.
- **Bucket:** all public access is blocked.

## 6.2 Observability

- Logs: JSON on stdout via `tracing`, filter `RUST_LOG` (default `info,rmcp=warn`). On AWS they go
  into a CloudWatch log group with 14-day retention. On Azure they go to a workspace-based
  Application Insights with a Log Analytics workspace, 30-day retention. That the custom handler's
  stdout reaches Application Insights is not verified yet.
- Key events: catalog loaded (count, source, ETag), `starting` (allowed hosts, git SHA),
  `skills reloaded`, `skills refresh failed`, `skills refresh timed out`, and in platform mode the
  warning `MCP_AUTH=platform: /mcp trusts the platform in front to authenticate`.
- Version: `GET /version` returns the git SHA of the build (`-dirty` suffix for uncommitted
  builds). The MCP server info version is `<crate version>+<sha>`.
- Health: `GET /healthz` returns `ok`; LWA uses it as the readiness check.

## 6.3 Resilience

- Instances share no state. Each warm instance keeps its own catalog snapshot, rebuilt on cold
  start.
- S3 and Blob refresh failures and timeouts keep the old skills. The next attempt is one interval later.
- A refresh is capped at `2 × SKILLS_FETCH_TIMEOUT_SECS`. A request waits at most
  `SKILLS_REFRESH_WAIT_MS` for it, then is served with the current skills. A whole Blob download
  times out after `SKILLS_FETCH_TIMEOUT_SECS`.
- Unpacking goes to a staging dir and is swapped in only on success.
- Cold start in S3 or Blob mode fails if the tarball cannot be fetched (no fallback).
- Skills rollback: restore an older S3 object version (S3 mode) or blob version (Blob mode), or
  redeploy an older build (bundled mode).

# 7. Key Decisions (ADRs)

No ADR files exist yet. D1 to D9 are evident from the code, README and commit history. D10 to
D14 and the revised D2, D4, D8 and D9 come from the Azure Functions deployment plan
[`backlog/done/2026-11-30-azure-functions-deployment.md`](../backlog/done/2026-11-30-azure-functions-deployment.md). Record new or revised decisions as ADRs in `docs/documents/architecture/adr/` with the
`lab-architecture-decision-records` skill.
<!-- TODO(owner): approve the ADR drafts ADR-0001 to ADR-0003 in that plan's "ADR drafts" section, then record D10 to D14 and the revised D2 and D4 as ADRs. -->

| ID | Decision | Status | Rationale |
|---|---|---|---|
| D1 | Rust with rmcp as the MCP SDK | Accepted | Official Rust SDK; its `skills-fs` feature provides the SEP-2640 skills catalog. |
| D2 | AWS Lambda + Lambda Web Adapter + Function URL as the AWS target | Accepted | The server stays a plain axum app that runs the same locally and on Lambda. A Function URL gives HTTPS without API Gateway. D10 adds Azure Functions as a second target. |
| D3 | Stateless MCP transport with JSON responses | Accepted | Protocol `2026-07-28` has no sessions, each invocation can land on a new instance, and the Function URL buffers responses. |
| D4 | On AWS, a static bearer token checked in the app (`MCP_AUTH=bearer`, the default); Function URL auth `NONE` | Accepted | MCP clients can send a header (`.mcp.json`); token generated and rotated by Terraform. Azure uses platform auth instead (D11). |
| D5 | Two skill sources: bundled (default) or S3 tarball | Accepted | Bundled is simplest. S3 changes skills without a redeploy (commit `dacd2f2`). |
| D6 | Request-driven S3 refresh with a bounded wait | Accepted | Lambda freezes between invocations, so timers do not work; an idle function makes no S3 calls. |
| D7 | Per-client `?skills=` glob filter | Accepted | Lets each project choose its skills from one endpoint (PR #2). Not access control. |
| D8 | Nix-based build (`shell.nix`) | Accepted | Pinned cross-compile toolchain (cargo-lambda, Zig, rustup) for arm64 (commit `76abbe1`) and, for Azure, x86-64. |
| D9 | `MCP_ALLOWED_HOSTS = *` by default on Lambda and Azure Functions | Accepted | The Function URL host and the Azure default hostname are known only after creation; the token (AWS) or Entra ID (Azure) is the access control. |
| D10 | Azure Functions Flex Consumption with the binary as a custom handler, as a second deployment target | Accepted | Self-hosted MCP servers on Azure Functions run as custom handlers on Flex Consumption (public preview). Linux Consumption retires on 2028-09-30, and Premium bills always-on instances. The app stays the same axum server. |
| D11 | `MCP_AUTH=platform` on Azure: Microsoft Entra ID built-in authentication in front, and the app trusts it | Accepted | Gives per-user identity, which a bearer token or a function key does not. The platform owns the `Authorization` header. Terraform always sets platform mode with `require_authentication = true`. The default stays `bearer`. |
| D12 | Azure Blob Storage skill source (`BlobSource`), read with the function's system-assigned managed identity | Accepted | Changes skills without a redeploy, like S3 mode (D5). Reuses `install` and `Refresher` (D6) unchanged. The managed identity needs no storage keys or SAS tokens. |
| D13 | Terraform root modules `terraform/aws/` and `terraform/azure/`; the cloud is the first script argument (`build.sh aws\|azure`, `deploy.sh aws\|azure`) | Accepted | Symmetric layout, chosen over keeping `terraform/` for AWS. Breaking: AWS state moves to `terraform/aws/` (README § Migrate to the split Terraform layout). `deploy.sh azure` uploads with `az functionapp deployment source config-zip`, because Terraform `zip_deploy_file` needs basic-auth publishing credentials. |
| D14 | One binary with both the S3 and the Blob SDK, no Cargo features | Accepted | No `cfg` branches and no larger test matrix. The possible cost is a larger Lambda zip and cold start (R14). |

# 8. Risks and Technical Debt

| ID | Type | Description | Severity | Mitigation |
|---|---|---|---|---|
| R1 | Risk | Terraform state is local (`terraform/aws/terraform.tfstate`) and holds the bearer token in clear text. Lost state also loses the deployment's tracking. The Azure state (`terraform/azure/terraform.tfstate`) is local too. | <!-- TODO(owner) --> | Use the commented-out S3 backend in `terraform/aws/versions.tf` (encrypted, locked), or the commented-out `azurerm` backend in `terraform/azure/versions.tf`. |
| R2 | Risk | One shared static token for all clients. No per-client identity, revocation or audit. A leak exposes every skill until rotation. | <!-- TODO(owner) --> | Rotate with `-replace=random_password.bearer`. <!-- TODO(owner): decide if per-client auth is needed. --> |
| R3 | Risk | Terraform sets `MCP_ALLOWED_HOSTS` to `*` by default in both modules, which disables the rmcp DNS-rebinding check. | <!-- TODO(owner) --> | Pin `allowed_hosts` to the Function URL host after the first apply (README § Host allowlist). <!-- TODO(owner): confirm which Host header the Azure custom handler receives before pinning allowed_hosts on Azure. --> |
| R4 | Risk | S3 mode: cold starts fail until the tarball is published, and whenever S3 is unreachable at cold start. Blob mode behaves the same way. | <!-- TODO(owner) --> | Publish the tarball right after the first apply. |
| R5 | Debt | The LWA layer version is pinned by hand (`lwa_layer_version`), with no automated update check. | <!-- TODO(owner) --> | Check the LWA README on upgrades. |
| R6 | Debt | README says to commit `.terraform.lock.hcl`, but `.gitignore` ignores `terraform/*/.terraform.lock.hcl`. | <!-- TODO(owner) --> | Decide one rule and align README and `.gitignore`. |
| R8 | Risk | The whole skill tree is held in memory on a 256 MB function (512 MB on Azure). A large skill set raises memory use. | <!-- TODO(owner) --> | rmcp skips skills over its per-skill file/byte limits; raise `memory_size` (AWS) or `instance_memory_mb` (Azure) if needed. |
| R9 | Risk | An MCP client cannot sign in with Entra ID. There is no Dynamic Client Registration, so each client needs a pre-configured client ID. Support differs per client (Claude Code, VS Code, MCP Inspector). | <!-- TODO(owner) --> | README documents the client ID setup and pre-authorization. The system test uses MCP Inspector. <!-- TODO(owner): confirm whether Claude Code supports a pre-configured OAuth client ID for Entra ID. --> |
| R10 | Risk | Self-hosted MCP servers on Azure Functions are public preview. The docs name Python, TypeScript, C# and Java SDKs only, so Rust runs as a generic custom handler. | <!-- TODO(owner) --> | The handler is plain HTTP with nothing SDK-specific. README § Test the Azure deployment proves it. |
| R11 | Risk | Platform mode with the platform auth misconfigured or turned off leaves `/mcp` open. | <!-- TODO(owner) --> | Terraform always sets `MCP_AUTH=platform` together with `require_authentication = true`, with no toggle. The AWS module never sets platform mode. Startup logs a warning. |
| R12 | Risk | First-deploy details on Azure are not verified: the exec bit in the zip, `SKILLS_DIR=/home/site/wwwroot/skills`, `/tmp` writable, the platform keeping `PORT=8080`, glibc compatibility of the x86-64 binary (it needs glibc 2.30 or later), `excluded_paths` with `Return401`, and stdout reaching Application Insights. No Azure deploy has run yet. | <!-- TODO(owner) --> | `archive_file` with `output_file_mode = "0755"`. The checklist in README § Test the Azure deployment covers each item. |
| R13 | Risk | Terraform creates Azure role assignments, so the deployer needs Owner or User Access Administrator rights. | <!-- TODO(owner) --> | README § Deploy to Azure lists it under prerequisites. |
| R14 | Risk | The Lambda zip and its cold start grow with the Azure SDK (D14). | <!-- TODO(owner) --> | Accepted with the one-binary decision. Measured on 2026-11-30 with `scripts/build.sh`: `dist/aws/bootstrap` was 13,213,120 bytes before the Azure SDK and 12,984,112 bytes after, so no growth yet. Re-check on dependency updates. |
| R15 | Risk | Existing AWS deployments lose track of their resources if their local state is not moved to `terraform/aws/`. | <!-- TODO(owner) --> | README § Migrate to the split Terraform layout. `.gitignore` keeps the old `terraform/*.tfstate` patterns, so unmigrated state stays out of git. |

## 8.1 Limitations

- No per-client authorization: `?skills=` is a view filter, not access control.
- No streaming (SSE) responses: the Function URL is `BUFFERED`, and the server answers plain JSON
  on both targets. Streaming through the Azure Functions host is not verified.
- No server-initiated notifications (for example `resources/list_changed`): the transport is
  stateless.
- S3 or Blob mode: warm functions see a new tarball only after the next authenticated `/mcp` request
  once `SKILLS_REFRESH_SECS` has passed. `SKILLS_REFRESH_SECS = 0` means cold start only.
- Bundled mode: skills change only with a redeploy.
- Only regular files and directories in the tarball are served; links are dropped.
- Blob mode works only on Azure: `BlobSource` authenticates with the function's managed identity.
  Local runs use bundled mode.
- The Azure module offers no S3 mode, and the AWS module offers no Blob mode.
- The Azure deployment needs an existing Entra app registration. Terraform does not create it.
- There is no verified `.mcp.json` for the Azure deployment yet (R9).
