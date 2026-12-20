# Move `/mcp` authentication to API Gateway

## Goal

The `/mcp` request path in the Lambda must contain no authentication code. An API Gateway HTTP API
authenticates every `/mcp` call with its native JWT authorizer before the Lambda runs. There is no
authorizer Lambda. The Entra login routes (`/oauth/*`, `/.well-known/*`) stay in the same Lambda,
with their own routes. Done means every acceptance criterion below passes.

## Current state

- A Lambda Function URL (auth `NONE`) fronts one Lambda. `src/auth.rs` (`require_auth`) accepts
  the static bearer token or an Entra v2 token, and `src/entra.rs` validates `iss`, `aud`,
  signature and the `roles` claim against a lazily fetched JWKS.
- `src/oauth.rs` serves the discovery documents and the stateless `/oauth/authorize` and
  `/oauth/token` pass-through (ADR-0001, ADR-0004).
- Terraform does nothing on Entra. The four `entra_*` variables become `ENTRA_*` environment
  variables. App registrations, the app role and user assignments are made by hand.
- The Function URL remaps `WWW-Authenticate` to `x-amzn-Remapped-www-authenticate`, so clients
  never see the `401` hint and discover the login through `/.well-known` instead.

## Approach

Put an API Gateway **HTTP API** in front of the Lambda and let its native JWT authorizer check the
Entra token. Authorization moves from the `roles` claim to the `scp` claim plus Entra's
"Assignment required" setting. Decided with the owner.

- **JWT authorizer.** Type `JWT`, identity source `$request.header.Authorization`, `issuer`
  `https://login.microsoftonline.com/<tenant>/v2.0`, `audience` `[<entra_client_id>]`. The gateway
  fetches the signing keys from the issuer's OIDC metadata. It checks signature, `iss`, `aud`,
  `exp` and `nbf`.
- **Scope check.** The `/mcp` route sets `authorization_scopes`. The gateway requires at least one
  of them in the token's `scp` (or `scope`) claim. Entra puts the short name in `scp` (`skills.read`),
  not the full `api://<client>/skills.read`, so Terraform derives the short names from
  `entra_scope`.
- **Who may log in.** `roles` is no longer checked. A scope is granted by consent, so per-user
  restriction comes from "Assignment required" on the Entra enterprise application: Entra then
  issues no token to an unassigned user. This setting is manual (not in Terraform) and must be on.
  Decided with the owner. The `Skills.Reader` app role is no longer used.
- **Why HTTP API, not REST API.** REST has no native JWT authorizer, so it would need a Lambda
  authorizer. HTTP API has no stage path prefix on the `$default` stage, so the server needs no
  `MCP_BASE_PATH`, and it serves binary `/bundle` responses without binary media types.
- **`401` and `WWW-Authenticate`.** The JWT authorizer answers `401` for a missing or invalid
  token and `403` for a missing scope. The gateway writes the response; it cannot carry
  `resource_metadata`. Clients discover the login through
  `/.well-known/oauth-protected-resource`, as they do behind the Function URL today (the MCP
  specification requires clients to support both). **Verify in T1.**
- **Static token.** Dropped: the JWT authorizer accepts only JWTs. The `bearer` secret, its
  environment variable, `lambda/bootstrap` fetch, outputs and docs go away. The bundle signing key
  secret stays (ADR-0007, amended). Decided with the owner.
- **Main Lambda.** `require_auth`, `Gate`, `Auth`, `BearerToken`, the JWKS code and the
  `jsonwebtoken` dependency leaves the `skills-server` crate. `/mcp` receives only
  requests that passed the gateway. The OAuth routes in `src/oauth.rs` stay in the same Lambda and
  keep their own routes. They use the Entra tenant and scope settings, not token validation.
- **Route layout.** Fail closed: no `$default` route. Every route is listed, so an unlisted path
  gets `404` from the gateway and never reaches the Lambda unauthenticated.
- **No bypass.** The Function URL and its two public permissions are removed. The Lambda
  accepts invocations only from the API's execution ARN.
- **Domain.** The default `execute-api` URL (`https://<id>.execute-api.<region>.amazonaws.com`,
  no prefix) works first. An optional custom domain (`domain_name`, `certificate_arn`,
  `route53_zone_id`, `disable_default_api_endpoint`) maps the `$default` stage to the root.
- **Throttling.** Stage-wide `api_rate_limit` and `api_burst_limit` (same defaults as before);
  closes part of ARCHITECTURE R12 for `/oauth/token`.
- **Local development.** `cargo run` has no gateway, so the app has an `MCP_AUTH_DISABLED`
  mode. It starts only when the server binds to loopback and `MCP_ALLOWED_HOSTS` is unset (loopback
  hosts only), never on Lambda. Decided with the owner. Without it, the
  app starts only on Lambda (`AWS_LAMBDA_FUNCTION_NAME` set).
- **Identity in the app.** The gateway context reaches the app in the `x-amzn-request-context`
  header that Lambda Web Adapter adds. For an HTTP API it holds
  `authorizer.jwt.claims` (`sub`, `oid`, `preferred_username`, `scp`). The app logs them per
  request. It validates nothing.

### Interfaces (contract between the parts)

| Item | Name |
|---|---|
| App env (Entra login routes) | `ENTRA_TENANT_ID`, `ENTRA_SCOPE`: both or none; none mounts no OAuth routes |
| Removed app env | `MCP_BEARER_TOKEN`, `ENTRA_CLIENT_ID`, `ENTRA_REQUIRED_ROLE`, `MCP_BEARER_TOKEN_SECRET_ARN`, `MCP_BEARER_TOKEN_SECRET_VERSION` |
| New app env | `MCP_AUTH_DISABLED` (`1` or `true`, local only) |
| Kept app env | `BUNDLE_SIGNING_KEY` (read from Secrets Manager by `lambda/bootstrap`), `MCP_ALLOWED_HOSTS`, `PORT` |
| Terraform variables, Entra | `entra_tenant_id`, `entra_client_id` (JWT audience), `entra_scope`: all three required, no default |
| Removed Terraform variables | `entra_required_role`, `api_stage_name`, `authorizer_cache_ttl_secs` |
| New Terraform variables | `domain_name`, `certificate_arn`, `route53_zone_id`, `disable_default_api_endpoint`, `api_rate_limit`, `api_burst_limit` |
| Terraform outputs | `api_url` (base URL, no trailing slash), `mcp_endpoint` (`<api_url>/mcp`); remove `function_url`, `bearer_token_secret` |
| Build | one binary, `skills-server`; `dist/bootstrap` + `dist/skills-server` as before |

| Route | Authorizer | Notes |
|---|---|---|
| `ANY /mcp` | JWT + scope | `401` or `403` from the gateway |
| `GET /bundle/{name}` | no | signed URL |
| `GET /.well-known/{proxy+}`, `GET /oauth/authorize`, `POST /oauth/token` | no | pass-through, same Lambda |
| `GET /healthz`, `GET /version` | no | |

## Impact

| Component | Impact | Files |
|---|---|---|
| `/mcp` auth | **Breaking:** library users lose `AppConfig.auth`, `Auth`, `BearerToken`; `AppConfig` gains the Entra login settings only | `src/auth.rs` (removed), `src/entra.rs`, `src/lib.rs`, `src/main.rs`, `src/caller.rs`, `Cargo.toml` |
| Config | **Breaking:** static token and `roles` check gone; Entra becomes required for deployments; "Assignment required" must be on | `terraform/*`, docs |
| Terraform | HTTP API, `$default` stage, JWT authorizer, routes, integration, Lambda permission, throttling, optional custom domain; Function URL and bearer secret removed | `terraform/api.tf`, `main.tf`, `variables.tf`, `outputs.tf`, `terraform/bootstrap/*` |
| Build and deploy | `lambda/bootstrap` reads one secret; `deploy.sh` pins `allowed_hosts` to the API host | `lambda/bootstrap`, `scripts/deploy.sh`, `.github/workflows/deploy.yml` |
| Tests | Gateway-free integration tests for the app; bootstrap tests for one secret | `tests/http.rs`, `tests/usage_log.rs`, `tests/bootstrap.rs`, `tests/deploy.rs` |
| Docs and site | New request path, diagrams, local development, Entra setup (assignment required, no app role) | `docs/**`, `README.md`, `site/**` |
| ADRs | ADR-0008 amends ADR-0001 (where validation runs) and ADR-0007 (no bearer secret) and supersedes ADR-0001's Function URL assumption | `docs/documents/architecture/adr/` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Clients do not refresh on the gateway's `401` without `resource_metadata` | Med | High: hourly logins break | T1 spike with Claude Code, Copilot CLI and VS Code before relying on it |
| "Assignment required" is switched off by hand | Low | High: any tenant user who consents gets in | Documented as required; checked in the setup guide; a later `azuread` module can manage it |
| Existing clients keep the Function URL or the static token | High | Med: calls fail after cutover | New URL in the docs and the deploy output; announce the token removal |
| HTTP API 30 s integration timeout and 10 MB payload cap | Low | Low | MCP replies and bundle URLs are far below both |
| `/oauth/token` flood now also hits API Gateway | Low | Low | Stage throttling, closing part of ARCHITECTURE R12 |
| App reachable around the gateway by a misconfiguration | Low | High | Lambda permission scoped to the API ARN; app refuses to start off Lambda without `MCP_AUTH_DISABLED`; fail-closed routes; T7 calls the old URL and expects failure |
| `scp` short name differs from the configured scope | Low | Med: every call gets `403` | Terraform derives it from `entra_scope`; T7 checks AC-1 |

## Acceptance criteria

### AC-1: A valid Entra token with the scope reaches `/mcp`
**Given** an HTTP API with the JWT authorizer and an Entra tenant configured
**When** `POST /mcp` carries a v2 token with the right `iss`, `aud` and `scp`
**Then** the answer is `200` and the app log shows the caller's `sub`

### AC-2: A missing or invalid token gets `401`
**Given** the same API
**When** `POST /mcp` has no `Authorization` header, a malformed token or an expired token
**Then** the answer is `401` and the Lambda is not invoked

### AC-3: A token without the scope is refused
**Given** the same API
**When** the token is valid but its `scp` claim lacks the configured scope
**Then** the answer is `403`, and the Lambda is not invoked

### AC-4: An unassigned user gets no token
**Given** "Assignment required" is on for the enterprise application
**When** a user who is not assigned logs in
**Then** Entra refuses the login (`AADSTS50105`)

### AC-5: The `/mcp` path has no auth code
**Given** the built `skills-server` binary
**When** a request reaches `/mcp` without a gateway
**Then** it is served only with `MCP_AUTH_DISABLED` on loopback, the app refuses to start otherwise,
and no module of `skills-server` depends on `jsonwebtoken` or JWKS code

### AC-6: No route around the gateway
**Given** the deployed stack
**When** the old Function URL, a path that has no route, or a direct invoke without the API ARN is used
**Then** it fails

### AC-7: Login routes are unchanged
**Given** the existing `oauth.rs` and `tests/http.rs` OAuth tests
**When** they run, and a real login with Claude Code, Copilot CLI and VS Code runs against the deployed API
**Then** they pass without edits to the OAuth behaviour and each client logs in and refreshes

## Tasks

- [x] T1 — Spike on a deployment: the JWT authorizer's `401` and `403` bodies and headers, binary
  `/bundle` responses, and the three clients' login, refresh and metadata discovery without
  `resource_metadata`. Record facts under `docs/facts/aws-lambda/`. Needs AWS access. — AC-2, AC-7
- [x] T2 — ADR-0008 (`docs/documents/architecture/adr/0008-...md`).
- [x] T3 — Remove `require_auth`, `Gate`, `Auth`, `BearerToken` and the JWKS code from the app;
  add the `MCP_AUTH_DISABLED` guard; log the gateway claims; adapt the tests. — AC-5, AC-7
- [x] T4 — Terraform and build: HTTP API, JWT authorizer, routes, permission, throttling, optional
  custom domain; remove the Function URL and the bearer secret; `lambda/bootstrap`, `deploy.sh`,
  the deploy role. — AC-2, AC-3, AC-6
- [x] T5 — Docs, website, diagrams and ARCHITECTURE updates; `scripts/check-full.sh` where its tools exist.
- [x] T6 — Apply on AWS with admin credentials, turn "Assignment required" on, then check AC-1 to
  AC-7 and update the facts.

## Out of scope

- CloudFront and WAF.
- Managing Entra with Terraform (`azuread`) or switching to the `oauth21` endpoint (ADR-0004).
- Changing per-user skill filtering.
- A static token or any non-Entra credential.
