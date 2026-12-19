# ADR-0001: Entra ID auth via a stateless OAuth pass-through that strips `resource`

**Date**: 2026-11-29
**Status**: accepted
**Amended**: 2026-12-14 (`/oauth/token` accepts only the login grants and fields)
**Amended**: 2026-12-19 by [ADR-0008](0008-authenticate-mcp-with-an-api-gateway-jwt-authorizer.md) (API Gateway validates the token, not the app; the static token and the `roles` check go; the pass-through stays)
**Deciders**: Antonio Murgia

Plan: [backlog/done/2026-11-29-entra-id-auth.md](../../../../backlog/done/2026-11-29-entra-id-auth.md)

## Context

`/mcp` was protected by one shared static bearer token, with no per-user identity, revocation or
audit (ARCHITECTURE R2). Users should log in with Entra ID from their MCP client, and only users
with an app role should get in. The MCP Authorization spec lets clients discover the login from
Protected Resource Metadata (RFC 9728). A spike with Claude Code 2.1.332 showed that the client
and Entra cannot talk directly:

- Claude Code does not discover Entra's metadata from the v2 issuer URL
  ([fact](../../../facts/claude-code/claude-code-does-not-discover-entra-oauth-metadata.md)).
- Claude Code sends `resource=<server URL>`, and Entra rejects it with `AADSTS9010010`
  ([fact](../../../facts/entra-id/entra-rejects-mcp-resource-parameter.md)).
- Claude Code refuses a `resource` other than the server URL
  ([fact](../../../facts/claude-code/claude-code-requires-resource-to-match-server-url.md)).

## Decision

The server names itself as the OAuth authorization server and forwards the login to Entra
without `resource`
([fact](../../../facts/entra-id/entra-login-works-through-resource-stripping-pass-through.md)):

- Open routes, mounted only when Entra is configured:
  `/.well-known/oauth-protected-resource[/mcp]`, `/.well-known/oauth-authorization-server`,
  `GET /oauth/authorize` (`302` to Entra without `resource`) and `POST /oauth/token` (form
  forwarded without `resource`; Entra's status, `Content-Type` and body relayed).
- Amendment 2026-12-14 ([issue #58](https://github.com/tmnd1991/serverless-skills/issues/58)):
  `POST /oauth/token` accepts only the `authorization_code` and `refresh_token` grants. It
  forwards only `grant_type`, `code`, `code_verifier`, `refresh_token`, `client_id`,
  `redirect_uri` and `scope`. A missing grant gets `400` `invalid_request`, any other grant
  `400` `unsupported_grant_type`, without a call to Entra. We add no rate limit. An in-memory
  cap would let one attacker block real logins. CloudFront and WAF add infrastructure, cost and
  a new public URL. We do not restrict `client_id`: the server does not know it, and it is public.
- The pass-through is stateless. It stores nothing, holds no secret and logs only the status.
- `/mcp` accepts the static token or a v2 RS256 Entra token with exact `iss` and `aud` and the
  configured app role in `roles`. Each mechanism is optional; startup requires at least one.
- Keys come from the tenant JWKS, fetched lazily and cached per instance.
- The app registrations are created by hand. Terraform takes four optional `entra_*` variables.

## Alternatives Considered

### Alternative 1: `authorization_servers` pointing straight at Entra
- **Pros**: no OAuth routes in the server.
- **Cons**: depends on client discovery of Entra's metadata.
- **Why not**: Claude Code cannot discover it (spike).

### Alternative 2: `resource = api://<client id>` in the metadata
- **Pros**: Entra accepts that `resource`.
- **Cons**: differs from the server URL.
- **Why not**: Claude Code refuses it (spike).

### Alternative 3: JWT validation only, clients fetch tokens with `az`
- **Pros**: no pass-through, smallest server change.
- **Cons**: every user needs the Azure CLI and a token-refresh wrapper.
- **Why not**: rejected by the user after the spike.

### Alternative 4: Require a scope, or accept any tenant token
- **Pros**: no app role assignment to manage.
- **Cons**: any user of the tenant gets in.
- **Why not**: it does not limit *who* gets in. The app role does.

### Alternative 5: Terraform `azuread` provider for the app registration
- **Pros**: reproducible app registration.
- **Cons**: needs Azure directory write credentials to deploy.
- **Why not**: deploys must not need directory write access.

### Alternative 6: Fetch JWKS at cold start
- **Pros**: first Entra request is faster.
- **Cons**: adds latency and a cold-start failure mode to every request, static ones included.
- **Why not**: lazy fetch keeps static-token requests and cold starts free of Entra calls.

## Consequences

### Positive
- Users get per-user identity and role-based access. Removing a role assignment revokes access
  for new tokens; issued tokens stay valid until `exp`.
- The static token keeps working, so existing clients and deployments need no change.

### Negative
- `AppConfig.bearer_token` became `AppConfig.auth: Auth`, a breaking change for library users.
- New runtime dependencies: `jsonwebtoken` (`aws_lc_rs` backend), `reqwest` (rustls), `serde`,
  `serde_json`. Binary size and cold start grow.
  <!-- TODO(owner): record the `dist/bootstrap` size before and after (plan risk table). -->
- Hand-made app registrations are easy to misconfigure. [Entra ID](../../operations/entra-id.md) lists
  the steps.

### Risks
- The login depends on current Claude Code and Entra behaviour. A client that checks the metadata
  `issuer` against the token `iss` would break it (ARCHITECTURE R9). Mitigation: facts pin the
  behaviour with the Claude Code version; the static token keeps working.
- `/oauth/token` relays requests to the configured tenant for any caller. Mitigation: it reaches
  only that tenant, adds no capability over calling Entra directly, and logs no body.
  Amended 2026-12-14: the route relayed every grant, so anyone could guess passwords or client
  secrets from the Lambda's IP address. It now relays only the login grants and fields. Accepted:
  a flood of well-formed fake codes can still make Entra throttle that IP address
  (ARCHITECTURE R12). `reserved_concurrency` bounds the load; the static token keeps working.
- Advertised URLs come from the request `Host` and `X-Forwarded-Proto`. Mitigation: token
  validation does not depend on them; pinning `allowed_hosts` closes it.
