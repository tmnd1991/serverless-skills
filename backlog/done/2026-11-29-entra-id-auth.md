# Azure Entra ID as an alternative auth mechanism for `/mcp`

## Goal

Let MCP clients authenticate to `/mcp` with an Entra ID access token in addition to the static
bearer token. Clients such as Claude Code discover the login via the MCP Authorization spec
(Protected Resource Metadata, RFC 9728) and run the OAuth login themselves. Access is limited to
users holding a configured Entra app role.

## Current state

- `src/auth.rs`: `BearerToken` and `require_bearer` (constant-time compare). A failure returns
  `401` with `WWW-Authenticate: Bearer`.
- `src/lib.rs`: `AppConfig { bearer_token, allowed_hosts }`; `build_router` layers
  `require_bearer` on `/mcp`, outside the `refresh` middleware.
- `src/main.rs`: `MCP_BEARER_TOKEN` is required; startup fails without it.
- `tests/http.rs`: integration tests build the real router with a static token.
- Terraform generates `random_password.bearer` and always sets `MCP_BEARER_TOKEN`.
- ARCHITECTURE.md R2: one shared static token, no per-client identity, revocation or audit.
- KB: spike facts in [docs/facts/entra-id/](../docs/facts/entra-id/README.md) and
  [docs/facts/claude-code/](../docs/facts/claude-code/README.md).

## Decisions (agreed with the user, 2026-11-29)

| Question | Decision |
|---|---|
| Mechanism | JWT validation **plus** MCP OAuth discovery (Protected Resource Metadata). |
| Coexistence | `/mcp` accepts a valid static token **or** a valid Entra token. Each is optional; startup requires at least one. |
| Authorization | The Entra token must carry a configured app role in `roles`. |
| Terraform | Optional input variables only. The Entra app registration is created outside Terraform. |
| Config shape | `AppConfig.auth: Auth` enum (`Static`, `Entra`, `Both`), not two `Option`s (RUST_GUIDELINES.md). |
| Spike outcome | Claude Code and Entra cannot talk directly. The server runs a stateless OAuth pass-through that strips `resource`. |

## Spike result (T1, done 2026-11-29)

- Claude Code does not find Entra's metadata from the v2 issuer URL
  ([fact](../docs/facts/claude-code/claude-code-does-not-discover-entra-oauth-metadata.md)).
- Entra rejects `resource=<server URL>` with `AADSTS9010010`
  ([fact](../docs/facts/entra-id/entra-rejects-mcp-resource-parameter.md)).
- Claude Code refuses a `resource` other than the server URL
  ([fact](../docs/facts/claude-code/claude-code-requires-resource-to-match-server-url.md)).
- The pass-through below works end to end and yields a v2 token with `aud` = API client ID and
  `roles` = `["Skills.Reader"]`
  ([fact](../docs/facts/entra-id/entra-login-works-through-resource-stripping-pass-through.md)).

## Approach

**Configuration** (Entra is enabled only when all four are set):

| Env var | Terraform variable | Meaning |
|---|---|---|
| `ENTRA_TENANT_ID` | `entra_tenant_id` | Tenant GUID. `main.rs` derives the issuer `https://login.microsoftonline.com/<tid>/v2.0`, the JWKS URL `.../<tid>/discovery/v2.0/keys`, and the authorize and token URLs `.../<tid>/oauth2/v2.0/{authorize,token}`. |
| `ENTRA_CLIENT_ID` | `entra_client_id` | Client ID of the API app registration. Expected `aud`. |
| `ENTRA_REQUIRED_ROLE` | `entra_required_role` | App role value required in `roles`, e.g. `Skills.Reader`. |
| `ENTRA_SCOPE` | `entra_scope` | Scope advertised in `scopes_supported`, e.g. `api://<client id>/skills.read`. |

If only some are set, startup fails with an error that names the missing ones.

**Validation** (new module `src/entra.rs`):
- Accept only v2 RS256 tokens (the app manifest must set `requestedAccessTokenVersion = 2`).
- Check the signature against the JWKS key whose `kid` matches the token.
- Check `iss` (exact), `aud` (exact), `exp` and `nbf` (60 s leeway), and the `roles` claim.
- JWKS is fetched lazily on the first Entra token, not at cold start. Static-token requests and
  cold starts make no call to Entra.
- Keys are cached in memory per instance. An unknown `kid` triggers one refetch, at most once
  every 5 minutes. A fetch times out after 5 s.

**Dispatch** in the `/mcp` middleware:
- A token that matches the static token (constant time) passes.
- Otherwise, if Entra is configured, the token is validated as a JWT.
- Outcomes: no token, or an invalid token, gives `401`. A valid token without the role gives
  `403` with `error="insufficient_scope"`. A JWKS fetch failure gives `503`, logged as a warning.

**Discovery and OAuth pass-through** (open routes, mounted only when Entra is configured):
- `GET /.well-known/oauth-protected-resource/mcp` and `GET /.well-known/oauth-protected-resource`:
  `{"resource": "<base>/mcp", "authorization_servers": ["<base>"], "scopes_supported": ["<ENTRA_SCOPE>"], "bearer_methods_supported": ["header"]}`.
- `GET /.well-known/oauth-authorization-server`:
  `{"issuer": "<base>", "authorization_endpoint": "<base>/oauth/authorize", "token_endpoint": "<base>/oauth/token", "response_types_supported": ["code"], "grant_types_supported": ["authorization_code", "refresh_token"], "code_challenge_methods_supported": ["S256"], "token_endpoint_auth_methods_supported": ["none"], "scopes_supported": ["<ENTRA_SCOPE>"]}`.
- `GET /oauth/authorize`: `302` to Entra's authorize URL with every query parameter except
  `resource`, in the same order.
- `POST /oauth/token`: forwards the form body without `resource` to Entra's token URL. It returns
  Entra's status, `Content-Type` and body. Body limit: 16 KiB. Timeout: 5 s. If Entra can't be
  reached, it answers `502`. Nothing is stored and nothing is logged except the status.
- A `401` on `/mcp` adds `resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"`
  to `WWW-Authenticate`.
- `<base>` is built from the request: the `Host` header, plus `X-Forwarded-Proto` (default
  `http`). The Function URL host is unknown before creation (same cycle as `allowed_hosts`).

**Dependencies**: `jsonwebtoken` (JWK and RS256), `reqwest` with rustls moved from
dev-dependencies to dependencies (JWKS fetch and token forwarding), `serde`/`serde_json`.

**Rejected alternatives**
- `authorization_servers` pointing straight at Entra: Claude Code can't discover it (spike).
- `resource = api://<client id>`: Claude Code refuses it (spike).
- JWT validation only, with clients fetching tokens via `az`: rejected by the user after the spike.
- Requiring a scope or accepting any token: these do not limit *who* gets in. The app role does.
- Terraform `azuread` provider: needs Azure directory write credentials to deploy.
- Fetching JWKS at cold start: adds latency and a cold-start failure mode to every request.

## Impact

| Component | Impact | Files |
|---|---|---|
| `bootstrap` auth | New Entra validator; middleware accepts static or Entra; 401 hint, 403, 503 | `src/auth.rs`, `src/entra.rs` (new) |
| OAuth pass-through | New module for metadata, authorize redirect and token forwarding | `src/oauth.rs` (new) |
| `AppConfig` (public lib API) | `bearer_token: BearerToken` replaced by `auth: Auth`. **Breaking for library users** (only `main.rs` and `tests/` today). | `src/lib.rs` |
| HTTP contract | New open routes: `/.well-known/oauth-protected-resource[/mcp]`, `/.well-known/oauth-authorization-server`, `/oauth/authorize`, `/oauth/token`. New `403` and `503` on `/mcp`. `WWW-Authenticate` gains `resource_metadata`. | `src/lib.rs` |
| Env config | `MCP_BEARER_TOKEN` becomes optional; four new `ENTRA_*` vars. Existing deployments keep working unchanged. | `src/main.rs` |
| Terraform | Four optional variables, passed as env vars only when set. Static token stays generated and set. | `terraform/variables.tf`, `terraform/main.tf`, `terraform.tfvars.example` |
| Dependencies | `jsonwebtoken`, `reqwest` (runtime), `serde`, `serde_json`; cargo-deny licenses | `Cargo.toml`, `deny.toml` |
| Docs | README (config, Entra setup, `.mcp.json` with OAuth client ID); ARCHITECTURE (§1.2, §2, §3, §6.1, D4, R2); new ADR | `README.md`, `docs/ARCHITECTURE.md`, `docs/documents/architecture/adr/` |
| Tests | Fake Entra server (JWKS and token endpoint) plus locally signed tokens | `tests/http.rs`, unit tests in `src/entra.rs`, `src/oauth.rs` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| A future Claude Code or Entra change breaks the pass-through, for example clients starting to validate the metadata `issuer` against the token `iss` | Low | High | Behaviour pinned in KB facts with the Claude Code version. Static token keeps working. |
| The token endpoint becomes a relay to Entra for any client in the tenant | Med | Low | It only reaches the configured tenant's token endpoint, adds no capability over calling Entra directly, holds no secret, and logs no body. |
| Hand-made app registration misconfigured (v1 tokens, wrong redirect URI, role not assigned, role value equal to scope value) | High | Med | README step-by-step setup, built from the spike. |
| Spoofed `Host` header changes the advertised URLs | Low | Low | Metadata only reflects the caller's own host. Token validation does not depend on it. Pinning `allowed_hosts` closes it. |
| Entra outage or slow JWKS/token calls | Low | Med | 5 s timeouts, cached keys. Static token keeps working. |
| Binary size and cold start grow (reqwest, jsonwebtoken) | Med | Low | rustls only, no default features. Compare `dist/bootstrap` size before and after. |

**Dependencies**
- External: the test tenant from the spike, for the manual end-to-end check (T11).

## Acceptance criteria

### AC-1: Static token still works
**Given** only `MCP_BEARER_TOKEN` is set
**When** a client calls `skills/list` on `/mcp` with that token
**Then** the response is `200`, and the `/.well-known/*` and `/oauth/*` routes answer `404`

### AC-2: Startup needs at least one mechanism
**Given** neither `MCP_BEARER_TOKEN` nor the `ENTRA_*` vars are set
**When** `main.rs` builds the config
**Then** it fails with an error naming both options

### AC-3: Partial Entra config is rejected
**Given** `ENTRA_TENANT_ID` is set but `ENTRA_CLIENT_ID` is not
**When** `main.rs` builds the config
**Then** it fails with an error naming `ENTRA_CLIENT_ID`

### AC-4: Valid Entra token with the role is accepted
**Given** Entra is configured and a token signed by a JWKS key, with correct `iss`, `aud`, unexpired, and `roles` containing the required role
**When** the client calls `skills/list` with it
**Then** the response is `200`

### AC-5: Entra token without the role is forbidden
**Given** an otherwise valid token whose `roles` lacks the required role, or has no `roles` claim
**When** the client calls `/mcp`
**Then** the response is `403` with `WWW-Authenticate` containing `error="insufficient_scope"`

### AC-6: Invalid Entra tokens are rejected
**Given** a token that is expired, has a wrong `aud`, a wrong `iss`, an unknown `kid`, a bad signature, or `alg` other than `RS256`
**When** the client calls `/mcp`
**Then** each answer is `401`

### AC-7: 401 points to the metadata
**Given** Entra is configured
**When** a request without a token hits `/mcp` with `Host: example.test` and `X-Forwarded-Proto: https`
**Then** the response is `401` and `WWW-Authenticate` contains `resource_metadata="https://example.test/.well-known/oauth-protected-resource/mcp"`

### AC-8: Protected Resource Metadata is served
**Given** Entra is configured
**When** a client calls `GET /.well-known/oauth-protected-resource/mcp` with `Host: example.test` and `X-Forwarded-Proto: https`
**Then** the response is `200` JSON with `resource` = `https://example.test/mcp`, `authorization_servers` = `["https://example.test"]` and `scopes_supported` = `[ENTRA_SCOPE]`

### AC-9: Both mechanisms coexist
**Given** both the static token and Entra are configured
**When** one request uses the static token and another a valid Entra token
**Then** both answers are `200`

### AC-10: JWKS is fetched lazily and cached
**Given** Entra is configured with a fake JWKS server
**When** the server starts, then serves a static-token request, then two Entra-token requests
**Then** the JWKS server sees zero requests before the first Entra request and exactly one in total

### AC-11: Unknown `kid` triggers one rate-limited refetch
**Given** cached keys that lack the token's `kid`, and the fake JWKS server now serves it
**When** the client calls `/mcp`
**Then** the server refetches once and answers `200`; a second unknown `kid` within 5 minutes gives `401` with no new fetch

### AC-12: JWKS unreachable
**Given** Entra is configured and the JWKS server is down, with no cached keys
**When** a client sends an Entra token
**Then** the answer is `503`, a warning is logged, and a static-token request still gets `200`

### AC-13: Unauthenticated requests never refresh skills
**Given** S3 mode with a refresher and Entra configured
**When** requests with a missing, invalid or role-less token hit `/mcp`
**Then** the refresher is not triggered

### AC-14: Authorization-server metadata is served
**Given** Entra is configured
**When** a client calls `GET /.well-known/oauth-authorization-server` with `Host: example.test` and `X-Forwarded-Proto: https`
**Then** the response is `200` JSON with `issuer` = `https://example.test`, `authorization_endpoint` = `https://example.test/oauth/authorize`, `token_endpoint` = `https://example.test/oauth/token` and `code_challenge_methods_supported` = `["S256"]`

### AC-15: Authorize redirects to Entra without `resource`
**Given** Entra is configured
**When** a client calls `GET /oauth/authorize?response_type=code&client_id=c&scope=s&resource=https%3A%2F%2Fexample.test%2Fmcp&state=x`
**Then** the response is `302` with `Location` = `<Entra authorize URL>?response_type=code&client_id=c&scope=s&state=x`

### AC-16: Token requests are forwarded without `resource`
**Given** Entra is configured with a fake token endpoint that echoes the form it receives with status `200`
**When** a client posts `grant_type=authorization_code&code=k&resource=https%3A%2F%2Fexample.test%2Fmcp` to `/oauth/token`
**Then** the fake endpoint receives the form without `resource`, and the client gets the fake's status, `Content-Type` and body

### AC-17: Token errors are relayed and outages answer 502
**Given** the fake token endpoint answers `400` with a JSON error body, or is down
**When** a client posts to `/oauth/token`
**Then** the client gets `400` with the same body, or `502` when the endpoint is down

### AC-18: End-to-end login (manual)
**Given** the deployed function with Entra configured and a `.mcp.json` carrying the public client ID
**When** a user who holds the role connects from Claude Code
**Then** Claude Code completes the Entra login and `skills/list` succeeds; a user without the role gets `403`

## Tasks

- [x] T1 — Spike: prove the Claude Code login against a real tenant. Done 2026-11-29; facts recorded.
- [x] T2 — `Auth` enum in `AppConfig`; `MCP_BEARER_TOKEN` optional. — AC-1, AC-2
- [x] T3 — `src/entra.rs`: `EntraConfig` (lib takes the URLs; `main.rs` derives them from the
  tenant ID) and token validation against a key set. Unit tests with locally signed tokens.
  (depends on T2) — AC-5, AC-6
- [x] T4 — JWKS fetcher: lazy fetch, cache, rate-limited refetch on unknown `kid`, 5 s timeout. (depends on T3) — AC-10, AC-11, AC-12
- [x] T5 — Middleware dispatch (static, then Entra), `401`/`403`/`503`, `resource_metadata`
  hint. It stays outside the refresher. (depends on T4) — AC-4, AC-5, AC-7, AC-9, AC-13
- [x] T6 — `src/oauth.rs`: both metadata documents, authorize redirect, token forwarding;
  mounted only when Entra is configured. (depends on T3) — AC-1, AC-8, AC-14, AC-15, AC-16, AC-17
- [x] T7 — `main.rs` env parsing for `ENTRA_*`, partial-config error. (depends on T3) — AC-2, AC-3
- [x] T8 — Integration tests in `tests/http.rs` with a fake Entra server. (depends on T5, T6) — AC-1 to AC-17
- [x] T9 — Terraform: four optional variables, env vars set only when non-null; tfvars example. (depends on T7)
- [x] T10 — Docs: README (env table, Entra app registration steps, `.mcp.json` OAuth example),
  ARCHITECTURE updates, ADR via `lab-architecture-decision-records`. (depends on T2–T9)
- [ ] T11 — Deploy to the test tenant and verify AC-18 manually. (depends on T9) Positive case verified
  2026-11-29 on the deployed function via `.mcp.json`. Open: the `403` case for a user without the role.

## Out of scope

- Terraform-managed app registration (`azuread` provider).
- A Terraform switch to stop generating or setting the static token. Code supports Entra-only;
  Terraform keeps setting `MCP_BEARER_TOKEN` as today.
- Per-skill authorization by role (for example roles that map to `?skills=` patterns).
- Multi-tenant apps and v1 tokens.
- Scope (`scp`) checks and app-only (client credentials) tokens.
- Dynamic client registration: clients use a pre-registered client ID.
- Other identity providers.
