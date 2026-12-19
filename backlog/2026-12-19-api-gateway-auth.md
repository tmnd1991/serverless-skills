# Move `/mcp` authentication to API Gateway

## Goal

The `/mcp` request path in the Lambda must contain no authentication code. API Gateway
authenticates every `/mcp` call before the Lambda runs. The Entra login routes (`/oauth/*`,
`/.well-known/*`) stay in the same Lambda, with their own routes. Done means every acceptance
criterion below passes.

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

Put an API Gateway REST API in front of the Lambda and replace the in-app check with a Lambda
authorizer.

- **Why not the native JWT authorizer.** It checks `iss`, `aud` and scopes only, not the `roles`
  claim. The owner decided to keep the `roles` check, and a manual Entra "Assignment required"
  setting is not managed by Terraform, so it cannot replace the check safely.
- **Why REST API, not HTTP API.** MCP clients refresh or log in again on `401`. An HTTP API
  Lambda authorizer denies with `403`. A REST API authorizer can answer `401` and its gateway
  responses can carry a `WWW-Authenticate` header with `resource_metadata`. **Verify this in
  T1 before building on it.** If a `401` is impossible, fall back to the HTTP API and test
  whether Claude Code, Copilot CLI and VS Code still refresh on `403`.
- **Authorizer.** A second Lambda built from this repository as a separate binary
  (`src/bin/authorizer.rs`, `lambda_runtime`). It reuses `Entra::verify` and the static-token
  comparison from `src/entra.rs` and `src/auth.rs`, moved into the library. Type `REQUEST`,
  identity source `Authorization`, result cached per token. It returns allow with a context
  (`sub`, `oid`, `preferred_username`, `roles`, `caller`) or answers `Unauthorized`
  (`401`). A missing role or an unavailable JWKS maps to the matching status.
- **Cache TTL.** A fixed `authorizer_cache_ttl_secs` (default 300). A removed role assignment
  stays effective for at most that long, on top of the token's own lifetime.
- **Main Lambda.** `require_auth`, `Gate`, `Auth` and the JWKS code leave the request path of the
  `skills-server` binary. `/mcp` receives only requests that passed the gateway. The OAuth
  routes in `src/oauth.rs` stay in the same Lambda and keep their own routes. They use the
  Entra tenant, client and scope settings, not token validation.
- **Route layout.** `/mcp` and `/bundle/*`: see the table below. The OAuth, discovery,
  `/healthz` and `/version` routes get no authorizer. `/bundle/{name}` stays open and is
  protected by its signed URL.
- **No bypass.** The Function URL and its two public permissions are removed. The Lambda
  accepts invocations only from the API's execution ARN.
- **Domain.** The deployment uses the API's default `execute-api` URL first. A custom domain is
  optional and out of scope. `base_url` and `MCP_ALLOWED_HOSTS` follow the new host.
- **Static token.** Kept in the authorizer, with the same Secrets Manager secret as today
  (ADR-0007). It is optional there, as it is in the app now. **Open question for the owner:**
  keep it, or drop it for deployed environments.
- **Local development.** `cargo run` has no gateway. The app keeps an opt-in
  `MCP_AUTH_DISABLED` mode that binds loopback only, and the docs describe running the
  authorizer logic through the tests. **Open question:** or keep a thin local auth middleware.
- **Identity in the app.** The gateway context reaches the app in the `x-amzn-request-context`
  header that Lambda Web Adapter adds. The app logs `sub` and `caller` per request. It does no
  validation.

| Route | Authorizer | Notes |
|---|---|---|
| `POST /mcp` | yes | `401` with `WWW-Authenticate` from the gateway response |
| `GET /bundle/{name}` | no | signed URL |
| `/oauth/*`, `/.well-known/*` | no | pass-through, same Lambda |
| `/healthz`, `/version` | no | |

## Impact

| Component | Impact | Files |
|---|---|---|
| `/mcp` auth | **Breaking:** library users lose `AppConfig.auth` and `auth::*`; new authorizer binary | `src/auth.rs`, `src/entra.rs`, `src/lib.rs`, `src/main.rs`, `src/bin/authorizer.rs`, `Cargo.toml` |
| Terraform | REST API, deployment, stage, authorizer function and permissions, gateway responses, throttling; Function URL removed; new output URL | `terraform/main.tf`, `variables.tf`, `outputs.tf` |
| Build | Second binary in the Lambda zip or a second zip | `build.rs`, `lambda/`, `scripts/`, `.github/workflows/deploy.yml` |
| Tests | Authorizer unit tests; gateway-free integration tests for the app | `tests/http.rs`, `tests/bootstrap.rs` |
| Docs | New request path; local development; Entra setup unchanged | `docs/ARCHITECTURE.md`, `docs/documents/operations/*`, `docs/facts/aws-lambda/function-url-remaps-www-authenticate-header.md` |
| ADRs | New ADR amends ADR-0001 (where validation runs) and supersedes its Function URL assumption | `docs/documents/architecture/adr/` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| The gateway cannot return `401` with `WWW-Authenticate`, and clients stop refreshing on `403` | Med | High: hourly logins break | T1 spike with Claude Code, Copilot CLI and VS Code before the rest |
| Authorizer cache keeps a revoked user in for the TTL | Med | Low | Short default TTL, documented |
| Authorizer cold start adds latency to the first call | Med | Low | Small binary, same runtime as today; measure in T6 |
| Existing clients keep the Function URL | High | Med: calls fail after cutover | New URL in the docs and the deploy output; keep the URL for one release if needed |
| REST API 29 s timeout and 10 MB payload cap | Low | Low | MCP replies and bundle URLs are far below both |
| `/oauth/token` flood now also hits API Gateway | Low | Low | Per-route throttling on the gateway, closing part of ARCHITECTURE R12 |
| App reachable around the gateway by a misconfiguration | Low | High | Lambda permission scoped to the API ARN; a test in T6 calls the old URL and expects failure |

## Acceptance criteria

### AC-1: A valid Entra token with the role reaches `/mcp`
**Given** an API with the authorizer and an Entra tenant configured
**When** `POST /mcp` carries a v2 token with the right `iss`, `aud` and role
**Then** the answer is `200` and the app log shows the caller's `sub`

### AC-2: A missing or invalid token gets `401` with a login hint
**Given** the same API
**When** `POST /mcp` has no `Authorization` header, a malformed token or an expired token
**Then** the answer is `401` with `WWW-Authenticate: Bearer resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"`

### AC-3: A token without the role is refused
**Given** the same API
**When** the token is valid but its `roles` claim lacks the configured role
**Then** the answer is `403`, and the Lambda is not invoked

### AC-4: The static token still works
**Given** the static token is configured
**When** `POST /mcp` carries it
**Then** the answer is `200`; a wrong token gets `401`

### AC-5: The `/mcp` path has no auth code
**Given** the built `skills-server` binary
**When** a request reaches `/mcp` without a gateway
**Then** it is served (only with `MCP_AUTH_DISABLED` on loopback), and no module of `skills-server` depends on `jsonwebtoken` or JWKS code

### AC-6: No route around the gateway
**Given** the deployed stack
**When** the old Function URL or a direct invoke without the API ARN is used
**Then** it fails

### AC-7: Login routes are unchanged
**Given** the existing `oauth.rs` and `tests/http.rs` OAuth tests
**When** they run, and a real login with Claude Code, Copilot CLI and VS Code runs against the deployed API
**Then** they pass without edits and each client logs in and refreshes

## Tasks

- [ ] T1 — Spike on a scratch stack: REST API with a `REQUEST` authorizer that answers `401`, a gateway response with `WWW-Authenticate`, and LWA behind it. Check the three clients refresh. Write a fact under `docs/facts/aws-lambda/` and pick REST or HTTP API. — AC-2
- [ ] T2 — Write the new ADR with `lab-architecture-decision-records` after the owner approves this plan (depends on T1).
- [ ] T3 — Move `Entra::verify` and the token comparison into a library module and add `src/bin/authorizer.rs` with tests for allow, deny, missing role and JWKS outage (depends on T2). — AC-1, AC-3, AC-4
- [ ] T4 — Remove `require_auth` and `Gate` from the app, add `MCP_AUTH_DISABLED`, log the gateway context, adapt the tests (depends on T3). — AC-5, AC-7
- [ ] T5 — Terraform and build: API, authorizer function, permissions, gateway responses, throttling; remove the Function URL; update the deploy workflow (depends on T3). — AC-2, AC-6
- [ ] T6 — Docs and ARCHITECTURE updates, fact update, then `scripts/check-full.sh` and a deployed check of AC-1 to AC-7 (depends on T4, T5).

## Out of scope

- A custom domain, CloudFront and WAF.
- Managing Entra with Terraform (`azuread`) or switching to the `oauth21` endpoint (ADR-0004).
- Changing the app role model or per-user skill filtering.
