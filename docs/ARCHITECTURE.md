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

The server runs on AWS Lambda. A Function URL exposes it, and a static bearer token protects
it. The skills come from one of two sources:

- **Bundled** (default): the skills are in the Lambda zip. A change needs a redeploy.
- **S3**: the function downloads a `skills.tar.gz` from S3. Warm functions refresh it without
  a redeploy.

## 1.2 Key Quality Attributes

| Attribute | Target |
|---|---|
| Performance | There is no latency target, but since we run on lambda, the smallest latency possible make us save money |
| Availability | 99% |
| Scalability | Stateless, unbounded |
| Security | Bearer token on `/mcp`, compared in constant time. HTTPS through the Function URL. Least-privilege IAM role. <!-- TODO(owner): confirm whether more is required (e.g. per-client identity). --> |
| Freshness (S3 mode) | The first authenticated `/mcp` request at least `SKILLS_REFRESH_SECS` (default 60 s) after the last check starts a refresh. That request sees the new skills if the refresh ends within `SKILLS_REFRESH_WAIT_MS`; later requests see them otherwise. |

## 1.3 Constraints

- **Stateless protocol.** MCP protocol `2026-07-28` has no `initialize` and no sessions. Each
  Lambda invocation can land on a new instance, so the server must keep no per-client state.
- **Buffered responses.** The Function URL uses `BUFFERED` invoke mode. The server answers with
  plain JSON, not SSE streams.
- **No background timers.** Lambda freezes an idle instance. Work happens only during a
  request.
- **Writable disk is `/tmp` only.** S3 mode unpacks skills to `/tmp/skills`.
- **Function URL host is unknown before creation.** The function cannot reference its own
  hostname in its environment, so the Terraform variable `allowed_hosts` defaults to `*`. The code default is loopback.
- **Runtime:** `provided.al2023`, arm64, 256 MB, 10 s timeout (Terraform defaults).
- **Development and builds use Nix** (`shell.nix`, loaded by `nix-shell` or direnv `.envrc`) to get a pinned toolchain. `scripts/build.sh` always runs in it.

# 2. Level 1 — System Context

```mermaid
flowchart LR
    client["MCP client<br/>(Claude Code, MCP Inspector, ...)"]
    maint["Maintainer<br/>(builds, deploys, publishes skills)"]
    server["skills-server<br/>(MCP server on AWS Lambda)"]
    s3[("Amazon S3<br/>skills bucket<br/>(S3 mode only)")]
    cw["Amazon CloudWatch Logs"]
    ci["Skills repo CI<br/>(optional publisher)"]

    client -- "MCP over HTTPS + Bearer token" --> server
    maint -- "terraform apply, curl /version" --> server
    maint -- "upload skills.tar.gz" --> s3
    ci -- "upload skills.tar.gz" --> s3
    server -- "GetObject (If-None-Match)" --> s3
    server -- "logs" --> cw
```

## 2.1 Actors and External Systems

| Name | Type | Description |
|---|---|---|
| MCP client | System | Any client that speaks MCP Streamable HTTP at protocol `2026-07-28`, for example Claude Code (README § Use it from a project). It sends the bearer token and can narrow the skills with `?skills=`. |
| Maintainer | Person | Builds the artifact, runs Terraform, rotates the token and publishes skills. |
| Skills repo CI | System | Optional. A pipeline in a separate skills repo that uploads the tarball to S3 (README example uses GitHub Actions). |
| Amazon S3 | System | Holds the versioned skills tarball in S3 mode. |
| Amazon CloudWatch Logs | System | Receives the function logs (14-day retention). |

# 3. Level 2 — Containers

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

## 3.1 Container Inventory

| Container | Technology | Responsibility |
|---|---|---|
| Function URL | AWS Lambda Function URL (`NONE`, `BUFFERED`) | Public HTTPS endpoint. No AWS auth; the app checks the token. |
| LWA extension | AWS Lambda Web Adapter, arm64 layer (version set in `lwa_layer_version`) | Turns Lambda invocations into HTTP requests to the app on port 8080. Waits for `/healthz` before it sends traffic. |
| bootstrap | Rust, axum 0.8, rmcp 3.12 | The MCP server. Routes: `GET /healthz` (open), `GET /version` (open, build git SHA), `POST /mcp` (bearer token). Holds the skills catalog in memory. |
| Skills bucket | Amazon S3, versioning on, public access blocked | Stores `skills.tar.gz` in S3 mode. Created only when `skills_source = "s3"`. |
| Log group | CloudWatch Logs | `/aws/lambda/<function_name>`, 14-day retention. |

## 3.2 Inter-Container Communication

| From | To | Protocol | Purpose |
|---|---|---|---|
| MCP client | Function URL | HTTPS, JSON-RPC (MCP Streamable HTTP) | `skills/list`, `skills/get`, `resources/list`, `resources/read`, `resources/directory/read` |
| Function URL | LWA → bootstrap | Lambda invoke, then HTTP on `localhost:8080` | Request forwarding |
| bootstrap | S3 | HTTPS, `GetObject` with `If-None-Match` | Cold-start download; conditional refresh (unchanged tarball costs one `304`) |
| bootstrap | CloudWatch Logs | stdout | JSON logs (`tracing`) |

## 3.3 Level 3 — Code Structure

The crate is a library plus a thin binary. Integration tests build the same router the
Lambda runs.

| Module | Responsibility | Boundaries |
|---|---|---|
| `src/main.rs` | Reads env vars, picks bundled or S3 mode, loads the catalog once, serves on `0.0.0.0:$PORT`, handles SIGTERM/Ctrl-C. | The only place that reads env vars, except AWS region and credentials, which `S3Source::new` resolves through `aws_config`. No request logic. |
| `src/lib.rs` | `SkillServer` (rmcp `ServerHandler`), `build_router` (routes, transport config, middleware), `Refresher` (request-driven S3 refresh), `AllowedHosts`, `AppConfig`, `GIT_SHA`. Re-exports `BearerToken`, `BoxFuture`, `S3Source` and `SkillSource`. | Owns the HTTP and MCP contract. Depends on `auth`, `filter` and `source`, which are private modules. |
| `src/auth.rs` | `BearerToken` newtype (non-empty, `Debug` prints `[REDACTED]`) and the `require_bearer` middleware (constant-time compare). | Knows nothing about MCP or skills. |
| `src/filter.rs` | `SkillFilter` parses `?skills=` globs (`!` excludes). `Visible` decides which skills and URIs a request may see. Invalid pattern → `-32602`. | Pure logic, no I/O. Narrows visibility only; it is not access control. |
| `src/source.rs` | `SkillSource` trait and `S3Source`. Downloads the tarball and unpacks it safely into a staging dir, then swaps it in for the root. | Extension point for new skill sources: implement `SkillSource` (`root`, `fetch(etag)`). Knows nothing about MCP. |
| `tests/http.rs` | Starts the real router on a random port. Checks open routes, auth, `skills/list`, `resources/read` and the filter. | Uses the public library API only. |

Middleware order on `/mcp`: `require_bearer` runs first, then `refresh` (S3 mode with `SKILLS_REFRESH_SECS` > 0), then
the rmcp `StreamableHttpService`. Unauthenticated requests never trigger S3 calls.

Invariants:

- The catalog (`rmcp::SkillCatalog`) is an in-memory snapshot of every file's bytes. A reload
  swaps the whole snapshot. Requests never read skill files from disk.
- A skill's `name` frontmatter must equal its folder name, otherwise rmcp rejects the skill.
- The transport is stateless: `NeverSessionManager`, `json_response = true`, no SSE keep-alive.
- At most one refresh runs at a time. Its start time is stamped before it runs, so a failing
  source is retried once per interval, not once per request.
- A failed refresh (S3 error, timeout, bad archive) keeps the old catalog.

# 4. Deployment

```mermaid
flowchart TB
    subgraph dev["Maintainer workstation"]
        build["scripts/build.sh<br/>(nix-shell, cargo lambda --arm64)"]
        dist[("dist/<br/>bootstrap, skills/")]
        tf["terraform/<br/>local state"]
        build --> dist --> tf
    end
    subgraph region["AWS region (default eu-west-1)"]
        fn["Lambda function + LWA layer"]
        furl["Function URL"]
        role["IAM role"]
        bucket[("Skills bucket<br/>(S3 mode)")]
        lg["Log group"]
    end
    tf -- "archive_file zip + apply" --> fn
    tf --> furl
    tf --> role
    tf --> bucket
    tf --> lg
```

| Environment / Node | Containers Deployed | Notes |
|---|---|---|
| Maintainer workstation | Build toolchain, Terraform | `scripts/deploy.sh` runs `build.sh`, then `terraform apply`, then prints `/version`. It never uploads skills. <!-- TODO(owner): no CI/CD pipeline exists in this repo; confirm whether deploys stay manual. --> |
| AWS Lambda (one function, default name `skills-server`) | LWA layer, `bootstrap`, bundled `skills/` (bundled mode) | Zip built from `dist/`. `source_code_hash` redeploys on any binary or skill change. |
| Lambda Function URL | — | `authorization_type = NONE`, plus the two resource-policy statements a public URL needs (`lambda:InvokeFunctionUrl`, `lambda:InvokeFunction` via URL). |
| S3 (S3 mode) | Skills tarball | Private, versioned. Rollback = restore an older object version. Publish once after the first apply, or cold starts fail. |

# 5. Technology Stack

- **Language:** Rust, edition 2024, stable toolchain (`rust-toolchain.toml`, target
  `aarch64-unknown-linux-gnu`).
- **MCP:** rmcp 3.12 (`server`, `skills-fs`, `transport-streamable-http-server`).
- **HTTP:** axum 0.8, tokio.
- **Auth:** `subtle` (constant-time token compare).
- **Filter:** `globset`.
- **S3:** `aws-config`, `aws-sdk-s3`; `flate2` + `tar` to unpack.
- **Logging:** `tracing`, `tracing-subscriber` (JSON).
- **Tests:** `cargo test`, `reqwest`, `tempfile`.
- **Build:** Nix (`shell.nix`, pinned nixpkgs; `.envrc` for direnv), cargo-lambda, Zig.
- **Dependency gates:** cargo-deny (`deny.toml`), cargo-machete, both from `shell.nix`.
- **Infrastructure:** Terraform ≥ 1.6, providers `aws ~> 6.0`, `archive ~> 2.4`,
  `random ~> 3.6`.
- **Runtime:** AWS Lambda `provided.al2023` arm64, AWS Lambda Web Adapter layer.

# 6. Cross-Cutting Concerns

## 6.1 Security

- **Authentication:** `/mcp` requires `Authorization: Bearer <token>`. The compare is constant
  time. A failure returns `401` with `WWW-Authenticate: Bearer`. `/healthz` and `/version` are
  open.
- **Token lifecycle:** Terraform generates a random 48-character token (`random_password`) and
  passes it as `MCP_BEARER_TOKEN`. The server refuses to start without it. Rotate with
  `terraform apply -replace=random_password.bearer`. Clients should read it from an env var
  (see README § Use it from a project), so config files hold no secret.
- **Authorization:** none per client. Any token holder sees every skill. `?skills=` only
  narrows the view.
- **DNS rebinding:** rmcp checks the `Host` header against `MCP_ALLOWED_HOSTS`. Default on
  Lambda is `*`; it can be pinned to the Function URL host after the first apply.
- **IAM:** the role has only `AWSLambdaBasicExecutionRole`. S3 mode adds `s3:GetObject` on the
  single tarball key.
- **Archive safety:** only regular files and directories are unpacked. Symlinks, hardlinks and
  paths that escape the root are skipped.
- **Bucket:** all public access is blocked.

## 6.2 Observability

- Logs: JSON on stdout via `tracing`, filter `RUST_LOG` (default `info,rmcp=warn`), into a
  CloudWatch log group with 14-day retention.
- Key events: catalog loaded (count, source, ETag), `starting` (allowed hosts, git SHA),
  `skills reloaded`, `skills refresh failed`, `skills refresh timed out`.
- Version: `GET /version` returns the git SHA of the build (`-dirty` suffix for uncommitted
  builds). The MCP server info version is `<crate version>+<sha>`.
- Health: `GET /healthz` returns `ok`; LWA uses it as the readiness check.

## 6.3 Resilience

- Instances share no state. Each warm instance keeps its own catalog snapshot, rebuilt on cold
  start.
- S3 refresh failures and timeouts keep the old skills. The next attempt is one interval later.
- A refresh is capped at `2 × SKILLS_FETCH_TIMEOUT_SECS`. A request waits at most
  `SKILLS_REFRESH_WAIT_MS` for it, then is served with the current skills.
- Unpacking goes to a staging dir and is swapped in only on success.
- Cold start in S3 mode fails if the tarball cannot be fetched (no fallback).
- Skills rollback: restore an older S3 object version (S3 mode), or redeploy an older build
  (bundled mode).

# 7. Key Decisions (ADRs)

No ADR files exist yet. The decisions below are evident from the code, README and commit
history. Record new or revised decisions as ADRs in `docs/documents/architecture/adr/` with the
`lab-architecture-decision-records` skill.

| ID | Decision | Status | Rationale |
|---|---|---|---|
| D1 | Rust with rmcp as the MCP SDK | Accepted | Official Rust SDK; its `skills-fs` feature provides the SEP-2640 skills catalog. |
| D2 | AWS Lambda + Lambda Web Adapter + Function URL | Accepted | The server stays a plain axum app that runs the same locally and on Lambda. A Function URL gives HTTPS without API Gateway. |
| D3 | Stateless MCP transport with JSON responses | Accepted | Protocol `2026-07-28` has no sessions, each invocation can land on a new instance, and the Function URL buffers responses. |
| D4 | Static bearer token checked in the app; Function URL auth `NONE` | Accepted | MCP clients can send a header (`.mcp.json`); token generated and rotated by Terraform. |
| D5 | Two skill sources: bundled (default) or S3 tarball | Accepted | Bundled is simplest. S3 changes skills without a redeploy (commit `dacd2f2`). |
| D6 | Request-driven S3 refresh with a bounded wait | Accepted | Lambda freezes between invocations, so timers do not work; an idle function makes no S3 calls. |
| D7 | Per-client `?skills=` glob filter | Accepted | Lets each project choose its skills from one endpoint (PR #2). Not access control. |
| D8 | Nix-based build (`shell.nix`) | Accepted | Pinned cross-compile toolchain (cargo-lambda, Zig, rustup) for arm64 (commit `76abbe1`). |
| D9 | `MCP_ALLOWED_HOSTS = *` by default on Lambda | Accepted | The Function URL host is known only after the function exists; the token is the access control. |

# 8. Risks and Technical Debt

| ID | Type | Description | Severity | Mitigation |
|---|---|---|---|---|
| R1 | Risk | Terraform state is local (`terraform/terraform.tfstate`) and holds the bearer token in clear text. Lost state also loses the deployment's tracking. | <!-- TODO(owner) --> | Use the commented-out S3 backend in `terraform/versions.tf` (encrypted, locked). |
| R2 | Risk | One shared static token for all clients. No per-client identity, revocation or audit. A leak exposes every skill until rotation. | <!-- TODO(owner) --> | Rotate with `-replace=random_password.bearer`. <!-- TODO(owner): decide if per-client auth is needed. --> |
| R3 | Risk | Terraform sets `MCP_ALLOWED_HOSTS` to `*` by default, which disables the rmcp DNS-rebinding check. | <!-- TODO(owner) --> | Pin `allowed_hosts` to the Function URL host after the first apply (README § Host allowlist). |
| R4 | Risk | S3 mode: cold starts fail until the tarball is published, and whenever S3 is unreachable at cold start. | <!-- TODO(owner) --> | Publish the tarball right after the first apply. |
| R5 | Debt | The LWA layer version is pinned by hand (`lwa_layer_version`), with no automated update check. | <!-- TODO(owner) --> | Check the LWA README on upgrades. |
| R6 | Debt | README says to commit `.terraform.lock.hcl`, but `.gitignore` ignores `terraform/.terraform.lock.hcl`. | <!-- TODO(owner) --> | Decide one rule and align README and `.gitignore`. |
| R7 | Debt | No CI pipeline in the repo (no `.github/workflows/`). Tests, clippy and fmt run only locally. | <!-- TODO(owner) --> | Add a GitHub Actions workflow. |
| R8 | Risk | The whole skill tree is held in memory on a 256 MB function. A large skill set raises memory use. | <!-- TODO(owner) --> | rmcp skips skills over its per-skill file/byte limits; raise `memory_size` if needed. |

## 8.1 Limitations

- No per-client authorization: `?skills=` is a view filter, not access control.
- No streaming (SSE) responses: the Function URL is `BUFFERED`.
- No server-initiated notifications (for example `resources/list_changed`): the transport is
  stateless.
- S3 mode: warm functions see a new tarball only after the next authenticated `/mcp` request
  once `SKILLS_REFRESH_SECS` has passed. `SKILLS_REFRESH_SECS = 0` means cold start only.
- Bundled mode: skills change only with a redeploy.
- Only regular files and directories in the tarball are served; links are dropped.
