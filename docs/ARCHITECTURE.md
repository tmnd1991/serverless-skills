# serverless-skills Architecture

C4 description of the serverless-skills. Read it before you change structure, boundaries or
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

The serverless-skills is an MCP server that serves a folder of Agent Skills (SEP-2640) over
Streamable HTTP. Each `skills/<name>/SKILL.md` folder is one skill. Every file in the folder is
a `skill://<name>/<path>` resource.

The server runs on AWS Lambda. An API Gateway REST API exposes it, and a Lambda authorizer
protects `/mcp`: a static bearer token, an Entra ID access token with a required app role, or
both. The server itself does no authentication. The skills come from one of two sources:

- **Bundled** (default): the skills are in the Lambda zip. A change needs a redeploy.
- **S3**: the function downloads a `skills.tar.gz` from S3. Warm functions refresh it without
  a redeploy.

## 1.2 Key Quality Attributes

| Attribute | Target |
|---|---|
| Performance | There is no latency target, but since we run on lambda, the smallest latency possible make us save money |
| Availability | 99% |
| Scalability | Stateless, unbounded |
| Security | `/mcp` accepts a static bearer token (constant-time compare), an Entra ID access token that carries the required app role, or both. Entra gives per-user identity. The API Gateway authorizer runs before the Lambda. HTTPS through the API Gateway. Least-privilege IAM role. |
| Freshness (S3 mode) | The first authenticated `/mcp` request at least `SKILLS_REFRESH_SECS` (default 60 s) after the last check starts a refresh. That request sees the new skills if the refresh ends within `SKILLS_REFRESH_WAIT_MS`; later requests see them otherwise. |

## 1.3 Constraints

- **Stateless protocol.** MCP protocol `2026-07-28` has no `initialize` and no sessions. Each
  Lambda invocation can land on a new instance, so the server must keep no per-client state.
- **Buffered responses.** API Gateway REST APIs buffer the Lambda answer. The server answers with
  plain JSON, not SSE streams.
- **No background timers.** Lambda freezes an idle instance. Work happens only during a
  request.
- **Writable disk is `/tmp` only.** S3 mode unpacks skills to `/tmp/skills`.
- **API host is unknown before creation.** The function cannot reference the API's
  hostname in its environment (the API depends on the function), so the Terraform variable `allowed_hosts` defaults to `*`, and
  `scripts/deploy.sh` pins it from the state on later deploys. The code default is loopback.
- **Runtime:** `provided.al2023`, arm64, 256 MB, 10 s timeout, 10 reserved concurrent executions (Terraform defaults).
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
    sm["AWS Secrets Manager<br/>(token, signing key)"]
    entra["Microsoft Entra ID<br/>(optional)"]
    user["User<br/>(holds the app role)"]

    client -- "MCP over HTTPS + Bearer token<br/>(checked by the API Gateway authorizer)" --> server
    client -- "OAuth discovery, authorize, token" --> server
    user -- "logs in (browser)" --> entra
    server -- "JWKS, token forwarding" --> entra
    maint -- "terraform apply, curl /version" --> server
    maint -- "upload skills.tar.gz" --> s3
    ci -- "upload skills.tar.gz" --> s3
    server -- "GetObject (If-None-Match)" --> s3
    server -- "GetSecretValue (cold start)" --> sm
    server -- "logs" --> cw
```

## 2.1 Actors and External Systems

| Name | Type | Description |
|---|---|---|
| MCP client | System | Any client that speaks MCP Streamable HTTP at protocol `2026-07-28`, for example Claude Code ([Connect a client](documents/usage/connect-a-client.md)). It sends a static or an Entra bearer token and can choose its skills with `?skills=`. With Entra, it discovers the login from the server metadata and runs the OAuth authorization code flow (PKCE `S256`) through the server pass-through. |
| User | Person | With Entra: logs in to Entra in the browser that the MCP client opens. Needs the app role `ENTRA_REQUIRED_ROLE`. |
| Microsoft Entra ID | System | Optional. Issues the v2 access tokens and publishes the signing keys (JWKS). The app registrations are created outside Terraform ([Entra ID](documents/operations/entra-id.md)). |
| Maintainer | Person | Builds the artifact, runs Terraform, rotates the token and publishes skills. |
| Skills repo CI | System | Optional. A pipeline in a separate skills repo that uploads the tarball to S3 (examples: [GitHub Actions](documents/operations/skills-from-s3.md#publish-from-ci), [GitLab](documents/operations/publish-from-gitlab.md)). For GitLab, `terraform/bootstrap/` can create the OIDC provider and the publish role. |
| Amazon S3 | System | Holds the versioned skills tarball in S3 mode. |
| AWS Secrets Manager | System | Holds the static bearer token and the bundle signing key. Terraform generates both. |
| Amazon CloudWatch Logs | System | Receives the function logs (90-day retention). |

# 3. Level 2 — Containers

```mermaid
flowchart LR
    client["MCP client"]
    subgraph aws["AWS account"]
        url["API Gateway REST API<br/>default execute-api URL, stage v1"]
        authz["Lambda authorizer<br/>(authorizer binary)"]
        subgraph fn["Lambda function (provided.al2023, arm64)"]
            lwa["LWA extension<br/>(layer)"]
            boot["bootstrap<br/>(launcher script)"]
            app["skills-server<br/>axum + rmcp on :8080"]
            tmp[("/tmp/skills<br/>(S3 mode)")]
            task[("/var/task/skills<br/>(bundled mode)")]
        end
        s3[("S3 bucket<br/>skills.tar.gz, versioned")]
        sm["Secrets Manager<br/>token, signing key"]
        logs["CloudWatch log group"]
    end
    entra["Microsoft Entra ID<br/>(optional)"]

    client -- "HTTPS" --> url
    url -- "/mcp only" --> authz
    authz -- "GET JWKS (lazy)" --> entra
    authz -- "GetSecretValue (token)" --> sm
    app -- "POST token (pass-through)" --> entra
    url --> lwa
    lwa -- "HTTP :8080<br/>readiness: GET /healthz" --> app
    boot -- "GetSecretValue" --> sm
    boot -- "exec" --> app
    app -- "load at cold start" --> task
    app -- "GetObject" --> s3
    app -- "unpack" --> tmp
    app -- "JSON logs on stdout" --> logs
```

## 3.1 Container Inventory

| Container | Technology | Responsibility |
|---|---|---|
| API Gateway | AWS API Gateway REST API, default `execute-api` URL, stage `v1` | Public HTTPS endpoint. `/mcp` runs the authorizer first; every other route is open. The stage name is a prefix of every URL (`MCP_BASE_PATH`). |
| authorizer | Rust, `lambda_runtime`; the same zip, started by `lambda/bootstrap` with `LAMBDA_BINARY=authorizer` | REQUEST authorizer for `/mcp`. Accepts the static token (constant-time compare) or an Entra v2 token with the required role. Answers `Unauthorized` (`401`), a deny policy (`403`) or an allow policy whose context carries the caller. The gateway caches the answer per `Authorization` header for `authorizer_cache_ttl_secs`. |
| LWA extension | AWS Lambda Web Adapter, arm64 layer (version set in `lwa_layer_version`, kept current by Renovate) | Turns Lambda invocations into HTTP requests to the app on port 8080. Waits for `/healthz` before it sends traffic. |
| bootstrap (launcher) | Bash, `curl` (both in the `provided.al2023` image) | The Lambda entry point. Reads one secret from Secrets Manager and replaces itself with the binary: `BUNDLE_SIGNING_KEY` for `skills-server`, `MCP_BEARER_TOKEN` for the authorizer (`LAMBDA_BINARY`). |
| skills-server | Rust, axum, rmcp | The MCP server. Routes: `GET /healthz` (open), `GET /version` (open, build git SHA; with `Accept: application/json` also the loaded and pending archives), `POST /mcp` (no check of its own: the gateway's authorizer has already run; the app logs the caller from the gateway context), `GET /bundle/{name}` (open; a signed URL replaces the token). Only with Entra configured, open: `GET /.well-known/oauth-protected-resource`, `GET /.well-known/oauth-protected-resource/mcp`, `GET /.well-known/oauth-authorization-server`, `GET /oauth/authorize` (`302` to Entra without `resource`), `POST /oauth/token` (login grants and listed fields only, forwarded to Entra; other grants get `400`, § 6.1). Unknown paths answer `404`. Holds the skills catalog in memory. |
| Skills bucket | Amazon S3, versioning on, public access blocked | Stores `skills.tar.gz` in S3 mode. Created only when `skills_source = "s3"`. |
| Secrets | AWS Secrets Manager, default `aws/secretsmanager` key | `<function_name>/bearer-token` and `<function_name>/bundle-signing-key`. |
| Log group | CloudWatch Logs | `/aws/lambda/<function_name>`, 90-day retention. |

## 3.2 Inter-Container Communication

| From | To | Protocol | Purpose |
|---|---|---|---|
| MCP client | API Gateway | HTTPS, JSON-RPC (MCP Streamable HTTP) | `skills/list`, `skills/get`, `resources/list`, `resources/read`, `resources/directory/read`. `tools/list` answers an empty list (the server has no tools; Copilot calls it). |
| Agent shell (`curl`) | API Gateway | HTTPS `GET /bundle/{name}` with a signed URL | Downloads a skill's files as `tar.gz` ([ADR 0002](documents/architecture/adr/0002-skill-files-via-signed-bundle-url.md)) |
| bootstrap (launcher) | Secrets Manager | HTTPS `GetSecretValue`, signed by `curl --aws-sigv4`, 2 s limit | Cold start: both secrets in parallel, each at the version ID in the function environment |
| API Gateway | authorizer | Lambda invoke (`REQUEST` authorizer event) | Checks `/mcp` credentials before the server runs |
| API Gateway | LWA → skills-server | Lambda invoke, then HTTP on `localhost:8080` | Request forwarding; the authorizer context arrives in `x-amzn-request-context` |
| skills-server | S3 | HTTPS, `GetObject` with `If-None-Match`; `ListObjectsV2` with `SKILLS_S3_PREFIX` | Cold-start download; conditional refresh (unchanged tarball costs one `304`); with a prefix, one listing per refresh |
| skills-server | CloudWatch Logs | stdout | JSON logs (`tracing`) |
| skills-server | Entra ID JWKS URL | HTTPS `GET`, 5 s timeout | Signing keys. Fetched on the first Entra token, cached per instance. An unknown `kid` causes a refetch. One fetch runs at a time. A successful refetch blocks new fetches for 5 minutes, a failed fetch for 30 s. |
| skills-server | Entra ID token endpoint | HTTPS `POST` form, 5 s timeout | `/oauth/token` pass-through of the `authorization_code` and `refresh_token` grants, listed fields only (§ 6.1). Relays Entra's status, `Content-Type` and body; `502` if Entra is unreachable. |

## 3.3 Level 3 — Code Structure

The crate is a library plus a thin binary. Integration tests build the same router the
Lambda runs.

| Module | Responsibility | Boundaries |
|---|---|---|
| `build.rs` | Generates the Rust types of `skillset.yaml` from its JSON Schema with typify. | Build time only. |
| `lambda/bootstrap` | The launcher (§ 3.1). Stops the start if a variable is missing or a secret cannot be read, and names it on stderr. | The only code that knows about Secrets Manager. Accepts alphanumeric secrets only. Prints no secret and no response body. |
| `src/main.rs` | Reads env vars, reads the optional `ENTRA_*` set (fails on a partial one) and `MCP_BASE_PATH`, refuses to start outside Lambda unless `MCP_AUTH_DISABLED=1` (loopback only), picks bundled or S3 mode and one or several archives (`SKILLS_*_URI(S)`, `SKILLS_DIR(S)`), loads the catalog once, serves on `0.0.0.0:$PORT` (`127.0.0.1` with `MCP_AUTH_DISABLED`), handles SIGTERM/Ctrl-C. | The only place that reads env vars, except AWS region and credentials, which `S3Source::sdk_config` resolves through `aws_config` once for all archives. No request logic. |
| `src/lib.rs` | `SkillServer` (rmcp `ServerHandler`), `build_router` (routes, transport config, middleware, `/version`), `load_catalog` and `load_catalogs` (directories), `AllowedHosts`, `AppConfig` (`entra: Option<EntraConfig>`, `allowed_hosts`, `base_path`, `bundle: BundleConfig`), `GIT_SHA`. Re-exports `ArchiveConfig`, `Authorizer`, `BearerToken`, `Decision`, `EntraUser`, `Identity`, `BoxFuture`, `BundleConfig`, `Catalog`, `EntraConfig`, `Discovery`, `Fetched`, `MAX_ARCHIVES`, `RefreshConfig`, `Refresher`, `S3Prefix`, `S3Source`, `SigningKey` and `SkillSource`. | Owns the HTTP and MCP contract. Each request takes one snapshot of the catalog and reads only from it. Depends on `auth`, `bundle`, `caller`, `catalog`, `entra`, `filter`, `http`, `keys`, `oauth`, `refresh`, `skillset`, `source` and `validate`, which are private modules. |
| `src/auth.rs` | `BearerToken` newtype (non-empty, `Debug` prints `[REDACTED]`) and `Authorizer`: `decide(Authorization header)` returns `Decision` (`Allow(Identity)`, `Unauthorized`, `Forbidden`, `Unavailable`). Static token first (constant-time compare), then Entra. | Used by the authorizer binary only. Knows nothing about HTTP, MCP or skills. |
| `src/bin/authorizer.rs` | The API Gateway `REQUEST` authorizer (`lambda_runtime`): reads `MCP_BEARER_TOKEN` and `ENTRA_*`, turns a `Decision` into an allow policy with the caller in its context, a deny policy, or the error `Unauthorized`. The policy covers the whole stage because the gateway caches it per token. | The only entry point that checks credentials. |
| `src/caller.rs` | `record_caller` middleware: reads the authorizer context (`caller`, `oid`, `username`) from the `x-amzn-request-context` header that Lambda Web Adapter adds, and stores a `Caller` for the `skill used` log line. | Validates nothing: the gateway has already decided. A missing context logs `auth=unknown`. |
| `src/entra.rs` | `EntraConfig` (`issuer`, `jwks_url`, `authorize_url`, `token_url`, `client_id`, `required_role`, `scope`; `EntraConfig::from_env` derives the URLs from `ENTRA_TENANT_ID`) and token validation: RS256 only, exact `iss` and `aud`, `exp`/`nbf` with 60 s leeway, required role in `roles`. JWKS cache with lazy fetch, one fetch at a time, and a wait after a refetch or a failed fetch. | Knows nothing about MCP. The server uses only the settings, the authorizer also the validation. |
| `src/oauth.rs` | Open routes, mounted only with Entra: Protected Resource Metadata (RFC 9728), authorization-server metadata, `/oauth/authorize` redirect without `resource` and filtered `/oauth/token` forwarding (login grants and listed fields only). | Stateless: stores nothing, logs only the token response status. |
| `src/bundle.rs` | `SigningKey` and `BundleConfig`, URL signing and checking, the open `/bundle/{name}` route and its `tar.gz`, the block appended to `SKILL.md` and the text of `bundle://<name>`. | Finds the skill set that serves the skill in the current snapshot and reads file bytes and permission bits from that skill set's directory; the catalog decides which files exist. |
| `src/http.rs` | `BaseUrl`: `<base>`, parsed from `X-Forwarded-Proto` (default `http`), `Host` (checked against `AllowedHosts`) and the configured `MCP_BASE_PATH` (`PublicUrl`). The `require_base_url` middleware stores it in the request extensions, or answers `400` or `403`. | Only a `BaseUrl` may build a URL of this server. Used by `bundle.rs`, `lib.rs` and `oauth.rs`. |
| `src/catalog.rs` | `Skillset` (one loaded archive: its rmcp `SkillCatalog`, manifest, member skills, directory), `Snapshot` (every loaded skill set, the pending archives, the routing of skill URIs) and `Catalog` (the current snapshot, swapped whole). | Knows nothing about HTTP, auth or S3. A snapshot is never changed after it is built. |
| `src/keys.rs` | `NameKey`: NFKC and lowercase form of names and URIs, with path ancestry. | Comparison only. Messages print the original spelling. |
| `src/skillset.rs` | Parses the optional `skillset.yaml` ([ADR 0003](documents/architecture/adr/0003-skill-set-manifest.md)) into a `Manifest`: `name`, `version` and `Members` (every skill, or the skills its `skills` globs allow). Deserializes into types that `build.rs` generates from `schemas/skillset.v1.schema.json`, which validate `manifestVersion`, `name` and `version`. Checks in Rust only what the generated types do not: a non-empty `skills` list and the glob syntax. | No manifest means every skill and no name. Chooses visibility only; it is not access control. |
| `src/filter.rs` | `SkillFilter` parses the manifest's globs (`!` excludes). `RequestFilter` parses `?skills=`: `@<skillset>` tokens (exact names) and skill globs all add, `!` tokens subtract last (`@backend,!git-old` is all of `backend` minus the skill `git-old`), and no parameter means every skill. A plain name no loaded skill has is ignored and logged as a warning, so one stale name does not fail the request. `Visible` decides which skills and URIs a request may see and routes each URI to the skill set that serves it. Invalid filter, empty `!` or unknown skill set → `-32602`. | Pure logic over a snapshot, no I/O. Chooses visibility only; it is not access control. |
| `src/validate.rs` | The rules for serving several archives: unique and selectable skill set names, no skill name in two archives, no skill root nested across archives, total size. Also the in-archive duplicate check. Reports every problem, sorted, up to 20. | Pure checks over loaded skill sets. |
| `src/refresh.rs` | `Refresher`: cold start (`start`, or `discover` to list the archives first and again before each refresh) and request-driven refresh. Slots that are never reused. Fetches all archives in parallel, builds the next snapshot, validates it, swaps it in. Pending archives, rejected versions, per-archive ETags. `RefreshConfig`, `ArchiveConfig`. | Uses `SkillSource` only. Takes the ETag from the loaded skill set, so a rejected version is never recorded. |
| `src/source.rs` | `SkillSource` trait (`id`, `fetch(etag, dest, max_bytes)`), `Fetched` and `S3Source`. `Discovery` trait (`id`, `list(limit)`) and `S3Prefix`, which lists `*.tar.gz` directly under a prefix. Unpacks the S3 response stream safely into the directory it is given (no tarball on disk). Refuses a tarball whose regular files exceed the byte budget. | Extension point for new skill sources. Knows nothing about MCP, skill sets or where the directory lives. |
| `tests/http.rs` | Starts the real router on a random port. Checks open routes, the OAuth routes against a fake Entra token endpoint, the base path, `skills/list`, `resources/read`, the filter, the skill set manifest, several skill sets with `@skillset`, and `/version` with a pending archive. Signs tokens with the test-only keys in `tests/fixtures/entra/`. | Uses the public library API only. |
| `tests/authorizer.rs` | The authorizer decision against a fake Entra JWKS server: static token, valid and invalid Entra tokens, missing role, JWKS caching, refetch limits and outages. Signs tokens with the test-only keys in `tests/fixtures/entra/`. | Uses the public library API only. |
| `tests/bundle.rs` | Integration test of the signed bundle download and the `SKILL.md` block. | Uses the public library API only. |
| `tests/bootstrap.rs` | Runs `lambda/bootstrap` against a fake Secrets Manager and a stub server. | Does not use the library. |
| `tests/deploy.rs` | Runs `scripts/deploy.sh` with a stub build, `terraform` and `curl`. | Does not use the library. |
| `tests/usage_log.rs` | Integration test of the `skill used` log line, in its own binary so no other test hits the callsite. | Uses the public library API only. |

Middleware order on `/mcp` in the server: `require_base_url` runs first, then `record_caller`, then
`refresh` (S3 mode with `SKILLS_REFRESH_SECS` > 0), then the rmcp `StreamableHttpService`. All are
route layers. `require_base_url` also covers the three OAuth metadata paths, the others only
`/mcp`. There is no auth middleware: the API Gateway authorizer decides before the request
arrives, and a request that fails it never reaches the Lambda or triggers S3 calls. The decision
itself is the flowchart in [§ 6.1](#61-security).

```mermaid
flowchart TD
    req["POST /mcp<br/>(already authorized by the gateway)"] --> b{"Host and scheme<br/>valid, host allowed?"}
    b -- malformed --> b400["400"]
    b -- "not allowed" --> b403["403"]
    b -- yes --> c["record_caller:<br/>authorizer context to the request"]
    c --> r["refresh skills if due<br/>(S3 mode)"]
    r --> m["rmcp: skills/list, skills/get,<br/>resources/read, ..."]
```

Invariants:

- Each skill set holds an `rmcp::SkillCatalog`, an in-memory copy of every file's bytes. The
  served state is one `Snapshot` of all skill sets. A refresh builds the next snapshot beside it
  and swaps it in once, so a request never sees skills of one version with the skill set of
  another, or one archive new and the other old. Each version is unpacked into its own directory
  under `/tmp/skills`. The directory is removed when the last request that holds the snapshot is
  done. After the load, only `GET /bundle/{name}` reads skill files from disk.
- After manifest filtering, no skill name is served by two archives, no two skill sets share a
  name, and no member skill root lies inside the root of another archive's member skill. The
  check runs at cold start and on every candidate snapshot, and a snapshot that fails is not
  served.
- A skill set has at least one member skill and no name twice among its members.
- A skill's `name` frontmatter must equal its folder name, otherwise rmcp rejects the skill.
- The transport is stateless: `NeverSessionManager`, `json_response = true`, no SSE keep-alive.
- At most one refresh runs at a time. Its start time is stamped before it runs, so a failing
  source is retried once per interval, not once per request.
- A failed refresh (S3 error, timeout, bad archive, tarball over `SKILLS_MAX_MB`, invalid
  `skillset.yaml`, an overlap) keeps the old snapshot. With several archives, updates of served
  archives apply together or not at all; an archive that was not served yet is admitted alone
  and never evicts a served skill. A version that is refused is not recorded, so it is fetched
  again.
- With `SKILLS_S3_PREFIX`, an archive that is no longer listed leaves the snapshot at that
  refresh. A failed, empty or too long listing on a refresh keeps the current archives.
- The tarball never sits in memory: it is streamed to `/tmp` and deleted after the unpack.

# 4. Deployment

```mermaid
flowchart TB
    subgraph dev["Maintainer workstation"]
        build["scripts/build.sh<br/>(nix-shell, cargo lambda --arm64)"]
        dist[("dist/<br/>bootstrap, skills-server,<br/>authorizer, skills/")]
        tf["terraform/<br/>S3 state"]
        build --> dist --> tf
    end
    subgraph region["AWS region (default eu-west-1)"]
        apigw["API Gateway REST API<br/>stage v1, throttling,<br/>gateway responses"]
        dom["Custom domain + ACM certificate<br/>+ base path mapping (optional)"]
        authz["Authorizer function<br/>(authorizer, no LWA)"]
        fn["Server function + LWA layer<br/>(skills-server)"]
        roles["IAM role per function"]
        secrets["Secrets Manager<br/>bearer token, signing key"]
        bucket[("Skills bucket<br/>(S3 mode)")]
        lg["Log groups"]
        dns["Route 53 record<br/>(optional)"]
    end
    tf -- "archive_file zip + apply" --> fn
    tf --> authz
    tf --> apigw
    tf --> dom
    tf --> dns
    tf --> roles
    tf --> secrets
    tf --> bucket
    tf --> lg
    dom --> apigw
    dns --> dom
    apigw -- "/mcp" --> authz
    apigw -- "all routes" --> fn
    authz -. "reads bearer token" .-> secrets
    fn -. "reads signing key" .-> secrets
```

| Environment / Node | Containers Deployed | Notes |
|---|---|---|
| Maintainer workstation | Build toolchain, Terraform | `scripts/deploy.sh` runs `build.sh`, then `terraform apply` with `allowed_hosts` pinned to the API host, then prints `/version`. It never uploads skills. |
| GitHub Actions (`deploy.yml`) | Build toolchain, Terraform | Runs `scripts/deploy.sh --no-skills` for `main` after approval in the `production` environment. Gets AWS credentials through OIDC. |
| AWS Lambda (one function, default name `skills-server`) | LWA layer, `bootstrap`, `skills-server`, bundled `skills/` (bundled mode) | Zip built from `dist/`. `source_code_hash` redeploys on any binary or skill change. |
| API Gateway REST API | — | Regional, default `execute-api` URL (or the optional custom domain: `domain_name`, `certificate_arn`, optional `route53_zone_id`; then no stage prefix and, by default, the `execute-api` endpoint is disabled), `*/*` binary media type, stage with throttling, a `REQUEST` authorizer on `/mcp`, `401`/`403` gateway responses that carry `WWW-Authenticate`. Lambda permissions allow only this API to invoke the two functions. |
| Authorizer function | — | Same zip, `LAMBDA_BINARY=authorizer`, its own role that reads only the bearer token secret. |
| S3 (S3 mode) | Skills tarball | Private, versioned. Rollback = restore an older object version. Publish once after the first apply, or cold starts fail. |

# 5. Technology Stack

Dependency versions are not listed here: `Cargo.toml` and `Cargo.lock` (Rust) and `terraform/versions.tf` (Terraform) are the source.

- **Language:** Rust, edition 2024, stable toolchain (`rust-toolchain.toml`, target
  `aarch64-unknown-linux-gnu`).
- **MCP:** rmcp (`server`, `skills-fs`, `transport-streamable-http-server`).
- **HTTP:** axum, tokio.
- **Auth:** `subtle` (constant-time token compare); `jsonwebtoken` with the `aws_lc_rs` backend
  (JWK and RS256), chosen over the `rust_crypto` backend to avoid the `rsa` crate advisory
  RUSTSEC-2023-0071.
- **HTTP client:** `reqwest` with rustls and aws-lc-rs (JWKS fetch, token forwarding; also used by tests).
  The server trusts only the bundled Mozilla roots (`webpki-root-certs`), not the host store.
- **JSON:** `serde`, `serde_json` (token claims, OAuth metadata).
- **Filter:** `globset`.
- **Skill set manifest:** JSON Schema `schemas/skillset.v1.schema.json`; `build.rs` generates the
  types with `typify`. `yaml_serde` parses, `serde_path_to_error` names the failing field.
  The generated code needs `regress` and `json-serde` at runtime.
- **S3:** `aws-config`, `aws-sdk-s3`; `flate2` + `tar` to unpack.
- **Logging:** `tracing`, `tracing-subscriber` (JSON).
- **Tests:** `cargo test`, `reqwest`, `tempfile`; a fake Entra server in `tests/http.rs` and `tests/authorizer.rs`.
- **Build:** Nix (`shell.nix`, pinned nixpkgs; `.envrc` for direnv), cargo-lambda, Zig.
- **Dependency gates:** cargo-deny (`deny.toml`), cargo-machete, both from `shell.nix`.
  `deny.toml` allows MPL-2.0 only for `version-ranges`, a build-time dependency of typify.
  cargo-machete ignores `regress` and `json-serde`, which only the generated code uses.
- **Infrastructure:** Terraform with the `aws`, `archive` and `random` providers (minimum Terraform
  version and provider constraints: `terraform/versions.tf`).
- **Runtime:** AWS Lambda `provided.al2023` arm64, AWS Lambda Web Adapter layer.

# 6. Cross-Cutting Concerns

## 6.1 Security

Who checks what, and where. The gateway authorizes `/mcp`; the server is open to the gateway
only and checks `Host` and signed bundle links itself.

```mermaid
flowchart LR
    c["MCP client"] --> g
    subgraph aws["AWS"]
        g["API Gateway<br/>throttling, TLS"]
        a["Authorizer Lambda<br/>token + role check"]
        s["Server Lambda<br/>no credential check on /mcp"]
    end
    g -- "/mcp: Authorization header" --> a
    a -- "allow + caller context,<br/>or 401 / 403" --> g
    g -- "authorized /mcp" --> s
    g -- "open routes: /healthz, /version,<br/>/.well-known/*, /oauth/*, /bundle/*" --> s
    s -. "/bundle: HMAC-signed URL" .- c
    a -- "JWKS" --> e["Entra ID"]
    s -- "token forwarding" --> e
```

How one `/mcp` request is authorized. The gateway caches the authorizer's answer per
`Authorization` header for `authorizer_cache_ttl_secs` (default 300), so the second request with
the same token skips the authorizer:

```mermaid
sequenceDiagram
    participant C as MCP client
    participant G as API Gateway
    participant A as Authorizer Lambda
    participant E as Entra ID (JWKS)
    participant S as Server Lambda
    C->>G: POST /mcp, Authorization: Bearer token
    alt answer cached for this token
        G->>G: reuse the cached policy
    else not cached
        G->>A: REQUEST event (headers, methodArn)
        alt static token matches
            A-->>G: Allow, context caller=static
        else Entra token
            A->>E: GET JWKS (first use or unknown kid)
            E-->>A: signing keys (cached per instance)
            A->>A: RS256, iss, aud, exp, nbf, role in roles
            A-->>G: Allow with oid and username, or Deny (no role)
        else missing or invalid token
            A-->>G: error Unauthorized
        end
    end
    alt Allow
        G->>S: invoke with the authorizer context
        S-->>C: 200 (the server logs who called)
    else Deny
        G-->>C: 403, WWW-Authenticate: Bearer error="insufficient_scope"
    else Unauthorized
        G-->>C: 401, WWW-Authenticate: Bearer resource_metadata=...
    end
```

The authorizer's decision, in order:

```mermaid
flowchart TD
    h{"Authorization:<br/>Bearer token?"} -- no --> u["Unauthorized: 401"]
    h -- yes --> st{"matches the<br/>static token?"}
    st -- yes --> ok["Allow, caller=static"]
    st -- no --> en{"Entra<br/>configured?"}
    en -- no --> u
    en -- yes --> kid{"RS256 token, JWKS key<br/>for its kid?"}
    kid -- "JWKS fetch failed" --> s5["authorizer error: 500<br/>(retry after 30 s)"]
    kid -- "no / unknown kid" --> u
    kid -- yes --> v{"signature, iss, aud,<br/>exp, nbf valid?"}
    v -- no --> u
    v -- yes --> role{"required role<br/>in roles?"}
    role -- no --> f["Deny: 403 insufficient_scope"]
    role -- yes --> ok2["Allow, caller=entra<br/>(oid, username in the context)"]
```

Entra login, once per user (refresh tokens keep it going; see
[Entra ID](documents/operations/entra-id.md) for the details):

```mermaid
sequenceDiagram
    participant C as MCP client
    participant G as API Gateway
    participant S as Server Lambda (OAuth routes)
    participant E as Entra ID
    C->>G: POST /mcp (no token)
    G-->>C: 401 + resource_metadata hint (gateway response)
    C->>G: GET /.well-known/oauth-protected-resource/mcp
    G->>S: open route
    S-->>C: resource, authorization server = this API
    C->>G: GET /.well-known/oauth-authorization-server (or openid-configuration)
    S-->>C: authorize and token endpoints on this API
    C->>G: GET /oauth/authorize (with resource)
    S-->>C: 302 to Entra, without resource
    C->>E: user logs in, Entra redirects to the client with a code
    C->>G: POST /oauth/token (code)
    S->>E: allowed fields only, without resource
    E-->>S: access token (+ refresh token)
    S-->>C: relayed unchanged
    C->>G: POST /mcp, Bearer access token
    Note over G: authorizer flow above
```

- **Authentication:** `/mcp` requires `Authorization: Bearer <token>`, checked by the API Gateway
  authorizer ([ADR 0008](documents/architecture/adr/0008-authenticate-mcp-in-an-api-gateway-authorizer.md)),
  not by the server. The authorizer accepts the static token (constant-time compare) or, with
  Entra configured, a v2 Entra access token: RS256 only, signed by a JWKS key whose `kid`
  matches, exact `iss` and `aud` (API client ID GUID), `exp` and `nbf` with 60 s leeway. Startup
  needs at least one mechanism. A failure returns `401` with
  `WWW-Authenticate: Bearer resource_metadata="<api url>/.well-known/oauth-protected-resource/mcp"`
  (a gateway response). A cached `kid` never waits for a JWKS fetch. A failed fetch keeps the
  cached keys. Uncached `kid`s then make the authorizer fail, and the gateway answers `500`, for
  30 s. `/healthz`, `/version`, the OAuth routes and `/bundle/{name}` are open.
- **No bypass:** the server has no Function URL. Only this API may invoke it (Lambda permission),
  and it refuses to start outside Lambda unless `MCP_AUTH_DISABLED=1` (loopback only).
- **Authorization:** an Entra token must carry `ENTRA_REQUIRED_ROLE` in `roles`, otherwise the
  authorizer denies and the gateway answers `403` with `error="insufficient_scope"`. Scopes (`scp`) are not checked. A valid token, static or
  Entra, sees every skill. `?skills=` only chooses what a client sees among them.
- **Challenge headers:** API Gateway returns `WWW-Authenticate` unchanged, so deployed clients
  see `resource_metadata`. The Function URL used to rename it
  ([fact](facts/aws-lambda/function-url-remaps-www-authenticate-header.md)).
- **Revocation window:** the gateway caches the authorizer's answer per token for
  `authorizer_cache_ttl_secs` (default 300 s). A removed role assignment stays effective that
  long, on top of the token's own lifetime.
- **Secret storage:** the static token and the bundle signing key live only in Secrets Manager.
  Terraform generates them as ephemeral values and stores them through write-only arguments, so
  they are in neither its state nor the function configuration, which holds ARNs and version IDs.
  A rotation changes the version ID, so Lambda replaces
  every warm instance.
- **Token lifecycle:** the static token has 48 random characters. Rotate it with
  `terraform apply -replace=aws_secretsmanager_secret_version.bearer`. Clients should read it from an env var
  (see [Connect a client](documents/usage/connect-a-client.md)), so config files hold no secret. Entra tokens are issued
  and refreshed by Entra through the `/oauth/token` pass-through. The metadata `scopes_supported`
  adds `offline_access` to `ENTRA_SCOPE`, so clients get a refresh token and log in once instead of
  each hour ([fact](facts/entra-id/entra-issues-refresh-token-only-with-offline-access.md)). The
  client keeps the refresh token. ADR-0004 records why this approach stays
  ([ADR](documents/architecture/adr/0004-keep-oauth-pass-through-for-entra-refresh.md)). The
  server stores no token and holds no client secret; the client is a public client. Revoke Entra access by removing the
  user's role assignment; tokens already issued stay valid until `exp`.
- **Bundle URLs:** `GET /bundle/{name}?exp=&sig=` has no bearer token, because the agent's shell
  does not hold it. `sig` is HMAC-SHA256 over `<name>\n<exp>` with `BUNDLE_SIGNING_KEY`
  (required, at least 32 bytes). The server compares it in constant time, then checks `exp`
  (`BUNDLE_URL_TTL_SECS`, default 300). A bad, missing or expired link answers `403` with an empty
  body; an unknown skill answers `404`. The URL is a bearer credential until `exp`. Terraform
  generates the key; rotate it with
  `terraform apply -replace=aws_secretsmanager_secret_version.bundle_key`.
- **OAuth pass-through:** `/oauth/authorize` and `/oauth/token` reach only the configured
  tenant's endpoints. `/oauth/authorize` drops `resource`. `/oauth/token` accepts only
  `grant_type` `authorization_code` or `refresh_token`. It forwards only `grant_type`, `code`,
  `code_verifier`, `refresh_token`, `client_id`, `redirect_uri` and `scope`, and drops every other
  field, such as `client_secret`. A missing `grant_type` gets `400` `{"error":"invalid_request"}`.
  Any other grant gets `400` `{"error":"unsupported_grant_type"}`. Neither calls Entra. The token
  route accepts at most 16 KiB and logs only the response status of Entra. It has no rate limit
  (R12). Advertised URLs come from the validated request `Host`; token validation does not depend on
  them.
- **Host and scheme:** `/mcp` and the OAuth metadata accept only `http` or `https` in
  `X-Forwarded-Proto`, and a plain host from `MCP_ALLOWED_HOSTS`. The bundle download command holds
  this URL, so a raw header value would be shell injection on the agent's machine. `/healthz` is
  not checked: the Lambda Web Adapter calls it with a local host. rmcp checks `Host` on `/mcp` again.
- **IAM:** the role has `AWSLambdaBasicExecutionRole` and `secretsmanager:GetSecretValue` on the
  two secrets. S3 mode adds `s3:GetObject` on the
  single tarball key.
- **Archive safety:** only regular files and the directories that hold them are unpacked. Symlinks, hardlinks and
  paths that escape the root are skipped.
- **Bucket:** all public access is blocked.

## 6.2 Observability

- Logs: JSON on stdout via `tracing`, filter `RUST_LOG` (default `info,rmcp=warn`), into a
  CloudWatch log group with 90-day retention.
- Key events: `skills catalog loaded` (skill and pending archive count), `skills loaded` and
  `skills reloaded` (per skill set: name, version, ETag, skills), `skill archive not loaded yet`,
  `skill archive found` and `skill archive removed` (prefix mode), `listing skill archives failed`,
  `starting` (allowed hosts, git SHA), `skills refresh failed` (also for an archive that timed out),
  `skill bundle too large to download` (skill, archive, bytes), `jwks fetch failed`,
  `token request forwarded` (status only), `token endpoint unreachable`.
- Version: `GET /version` returns the git SHA of the build (`-dirty` suffix for uncommitted
  builds). The MCP server info version is `<crate version>+<sha>`.
- Health: `GET /healthz` returns `ok`; LWA uses it as the readiness check.

## 6.3 Resilience

- Instances share no state. Each warm instance keeps its own catalog snapshot, rebuilt on cold
  start.
- S3 refresh failures and timeouts keep the old skills. The next attempt is one interval later.
- A refresh is capped at `2 × SKILLS_FETCH_TIMEOUT_SECS`. An archive that is not done by then
  counts as failed, and the others are still applied. A request waits at most
  `SKILLS_REFRESH_WAIT_MS` for it, then is served with the current skills.
- Loading the skills at cold start is capped at `SKILLS_START_TIMEOUT_SECS` (default 8; Terraform
  sets `timeout` - 4, because the launcher can take 2 s first).
  An archive that is not loaded by then counts as not fetched.
- In prefix mode both caps include the listing. A listing that is not done in time counts as failed.
- Unpacking goes to a new directory and is served only if the whole snapshot is valid; a refused
  version's directory is deleted.
- Memory: `SKILLS_MAX_MB` (default 30% of `memory_size`) refuses a tarball that would not fit
  twice in memory, instead of an out-of-memory kill ([Skill set size](documents/operations/skills-from-s3.md#skill-set-size)).
- A cold start fails if a secret cannot be read
  ([Secrets on Lambda](documents/operations/configuration.md#secrets-on-lambda)). The next request
  runs a fresh cold start. Warm instances do not need Secrets Manager.
- Cold start in S3 mode fails if no tarball can be fetched: the process exits before it
  listens and the request gets a 5xx. This is accepted. Lambda keeps no failed init, so the next
  request runs a fresh cold start, and the first one after a tarball is published (or S3 is
  reachable again) serves it. There is no bundled fallback. With several tarballs, one that
  cannot be fetched or unpacked is left pending and the others are served; one that unpacks
  but is invalid, an overlap, or a total over `SKILLS_MAX_MB` fails the start.
- Skills rollback: restore an older S3 object version (S3 mode), or redeploy an older build
  (bundled mode).

# 7. Key Decisions (ADRs)

ADRs live in [`docs/documents/architecture/adr/`](documents/architecture/adr/README.md). D1 to D9
below are evident from the code, docs and commit history and have no ADR file. Record new or
revised decisions as ADRs with the `lab-architecture-decision-records` skill.

| ID | Decision | Status | Rationale |
|---|---|---|---|
| D1 | Rust with rmcp as the MCP SDK | Accepted | Official Rust SDK; its `skills-fs` feature provides the SEP-2640 skills catalog. |
| D2 | AWS Lambda + Lambda Web Adapter + API Gateway REST API | Accepted | The server stays a plain axum app that runs the same locally and on Lambda. API Gateway gives HTTPS and runs the authorizer (D4). It replaced the Function URL. |
| D3 | Stateless MCP transport with JSON responses | Accepted | Protocol `2026-07-28` has no sessions, each invocation can land on a new instance, and the Function URL buffers responses. |
| D4 | Auth checked by an API Gateway Lambda authorizer, not the app ([ADR 0008](documents/architecture/adr/0008-authenticate-mcp-in-an-api-gateway-authorizer.md)). Static bearer token, Entra ID token with a required app role, or both | Accepted | MCP clients can send a header (`.mcp.json`); static token generated and rotated by Terraform, stored in Secrets Manager (D14); `/bundle` is the one open data route and uses a signed URL instead (D10). Entra via a stateless OAuth pass-through that strips `resource`: [ADR 0001](documents/architecture/adr/0001-entra-id-auth-via-oauth-pass-through.md). |
| D5 | Two skill sources: bundled (default) or S3 tarball | Accepted | Bundled is simplest. S3 changes skills without a redeploy (commit `dacd2f2`). |
| D6 | Request-driven S3 refresh with a bounded wait | Accepted | Lambda freezes between invocations, so timers do not work; an idle function makes no S3 calls. |
| D7 | Per-client `?skills=` filter: `@skillset` and skill globs add, `!` subtracts | Accepted | Lets each project choose its skills from one endpoint (PR #2). Tokens became additive in issue #43, so `@lab,simplify,glab` is a skill set plus two skills. Not access control. |
| D8 | Nix-based build (`shell.nix`) | Accepted | Pinned cross-compile toolchain (cargo-lambda, Zig, rustup) for arm64 (commit `76abbe1`). |
| D9 | `MCP_ALLOWED_HOSTS` is `*` on the first apply; `scripts/deploy.sh` pins it on later ones | Accepted | The API host is known only after the API exists, and then it is in the Terraform state. |
| D10 | Skill files reach the client through a signed bundle URL served from `bundle://<name>`; `SKILL.md` gets a fixed pointer to it | Accepted | No client writes MCP resources to disk and the shell holds no token: [ADR 0002](documents/architecture/adr/0002-skill-files-via-signed-bundle-url.md). |
| D11 | An optional `skillset.yaml` at the skills root names and versions the skill set and may narrow its skills with globs | Accepted | The publisher, not each client, decides which skills a root serves: [ADR 0003](documents/architecture/adr/0003-skill-set-manifest.md). |
| D12 | Several archives, each one skill set; no skill may be served by two of them; archives that cannot be fetched at cold start stay pending | Accepted | One tarball per team or purpose, checked as a whole before it is served: [ADR 0005](documents/architecture/adr/0005-several-skill-archives.md). |
| D13 | `SKILLS_S3_PREFIX`: the server lists the archives under an S3 prefix on each refresh | Accepted | The publisher repository becomes the only list of skill sets: [ADR 0006](documents/architecture/adr/0006-discover-skill-archives-by-s3-prefix.md). |
| D14 | The static token and the signing key live in Secrets Manager; a launcher script loads each into the binary that needs it (the authorizer, the server) | Accepted | They stay out of the function configuration and the Terraform state, and the server stays independent of AWS secret stores: [ADR 0007](documents/architecture/adr/0007-secrets-in-secrets-manager.md). |

# 8. Risks and Technical Debt

| ID | Type | Description | Severity | Mitigation |
|---|---|---|---|---|
| R1 | Risk | The Terraform state is in S3. Lost state loses the deployment's tracking. The state no longer holds the bearer token or the bundle signing key, but state versions from before the move to Secrets Manager hold the retired values in clear text. | <!-- TODO(owner) --> | The state bucket is private, encrypted and versioned, and the backend locks the state. The move replaced both secrets, so the old values no longer work. |
| R2 | Risk | The static token is shared by all its clients. It has no per-client identity, revocation or audit. A leak exposes every skill until rotation. Terraform always sets it, also with Entra configured. | <!-- TODO(owner) --> | Use Entra ID for per-user identity and role-based revocation ([Entra ID](documents/operations/entra-id.md)). Rotate the static token with `-replace=aws_secretsmanager_secret_version.bearer`. |
| R3 | Risk | `MCP_ALLOWED_HOSTS` is `*` after the first apply, and after a plain `terraform apply` without `allowed_hosts` in `terraform.tfvars`. Any well-formed `Host` is then accepted, so a forged one puts another host in the bundle download command and the OAuth metadata. | <!-- TODO(owner) --> | `scripts/deploy.sh` pins `allowed_hosts` to the API host from the second deploy on ([Host allowlist](documents/operations/maintenance.md#host-allowlist)). |
| R4 | Risk | S3 mode: cold starts fail until a tarball is published (with several, until at least one is), and whenever S3 is unreachable at cold start. With several tarballs, one that is missing stays pending: its skills are absent until a refresh finds it. Accepted: each failing request costs a cold start, and the first request after the tarball appears recovers (§ 6.3). | <!-- TODO(owner) --> | Publish the tarball right after the first apply. |
| R8 | Risk | The whole skill tree is held in memory, twice during a refresh. At 256 MB this fits about 76 MB of skill files. `SKILLS_MAX_MB` covers all tarballs together. A larger set is refused: warm instances keep the old skills, cold starts fail. | <!-- TODO(owner) --> | `SKILLS_MAX_MB` bounds the unpacked size (default 30% of `memory_size`). Raise `memory_size` for larger skill sets. rmcp skips skills over its per-skill file/byte limits. |
| R9 | Risk | The Entra login depends on current Claude Code and Entra behaviour, verified with Claude Code 2.1.332 (docs/facts/claude-code/, docs/facts/entra-id/). A client that starts to check the metadata `issuer` against the token `iss`, or other changes, can break the pass-through. | <!-- TODO(owner) --> | Behaviour pinned in KB facts with the Claude Code version. The static token keeps working. |
| R10 | Risk | A leaked bundle URL downloads one skill until `exp`. A compromised skills source can now ship scripts that the agent runs, not only text. Every deployment needs `BUNDLE_SIGNING_KEY`, or it does not start. | <!-- TODO(owner) --> | Short TTL, one skill per URL, read-only route. The bucket is private and versioned; Claude Code asks before running scripts unless the user allows them. |
| R11 | Risk | S3 mode: `/bundle` never refreshes the catalog (it reads the current snapshot, so it never mixes versions on one instance), and each warm instance has its own. After a publish, a link from an updated instance can reach an old one, which answers `404` for a new skill or sends the old files of an updated skill. | <!-- TODO(owner) --> | Accepted: skills change about once a day. An `/mcp` request that refreshes the old instance, or its replacement, ends the mismatch. Revisit if publishes become frequent. |
| R12 | Risk | `/oauth/token` is open and has no rate limit. A flood of well-formed requests with fake codes can make Entra throttle the Lambda's IP address. Entra logins and refreshes then fail. | <!-- TODO(owner) --> | Accepted. `reserved_concurrency` bounds the load. The static token keeps working. |
| R13 | Risk | The gateway shape (REST API on the default URL, stage prefix, `401` with `WWW-Authenticate`, binary `/bundle` responses, metadata discovery under the stage) was not verified on a deployment when ADR 0008 was written. | <!-- TODO(owner) --> | Check login and refresh with Claude Code, Copilot CLI and VS Code, and a `/bundle` download, after the first deploy; then record facts. The optional custom domain (`domain_name`) removes the stage prefix. |

## 8.1 Limitations

- No per-skill authorization: the Entra app role gates access to all skills, and any valid
  token sees every skill. `?skills=` and `skillset.yaml` are view filters, not access control.
- Entra: single tenant and v2 tokens only. No `scp` check, no app-only (client credentials)
  tokens, no dynamic client registration (clients use a pre-registered client ID).
- No streaming (SSE) responses: the REST API buffers the answer.
- No server-initiated notifications (for example `resources/list_changed`): the transport is
  stateless.
- S3 mode: warm functions see a new tarball only after the next authenticated `/mcp` request
  once `SKILLS_REFRESH_SECS` has passed. `SKILLS_REFRESH_SECS = 0` means cold start only.
- Bundled mode: skills change only with a redeploy.
- Only regular files and directories in the tarball are served; links are dropped.
- `resources/read` of `SKILL.md` returns the stored text plus a fixed block for skills that have other files; `skills/get` and `resources/list` report the size and digest of that text. A skill whose bundle is over 4.5 MB gets a block that advises against the download, and no `bundle://<name>`. The signed link is in the separate resource `bundle://<name>`. Only skills directly under the skills root whose names use letters, digits, `-`, `.` and `_` get the block.
- A skill folder with a nested skill puts the nested files in the parent's bundle. `?skills=` and `skillset.yaml` hide `bundle://<name>` of filtered skills. They do not filter the `/bundle` HTTP route.
