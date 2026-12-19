# ADR-0008: Authenticate `/mcp` in an API Gateway Lambda authorizer

**Date**: 2026-12-19
**Status**: accepted
**Deciders**: Antonio Murgia

Plan: [backlog/2026-12-19-api-gateway-auth.md](../../../../backlog/2026-12-19-api-gateway-auth.md)

Amends [ADR-0001](0001-entra-id-auth-via-oauth-pass-through.md) (where tokens are validated)
and [ADR-0007](0007-secrets-in-secrets-manager.md) (which function reads which secret).

## Context

The server checked the static token and the Entra token itself (`require_auth`, JWKS cache,
role check), and the Lambda Function URL had auth `NONE`. The owner wants authentication to be
transparent to the application: no OAuth or Entra token code on the `/mcp` path. Two facts
shaped the choice:

- API Gateway's native JWT authorizer (HTTP API) checks `iss`, `aud` and scopes, not the
  `roles` claim, and the owner keeps the role check. "Assignment required" on the Entra app
  would replace it, but Terraform does not manage Entra, so the setting could be switched off
  unnoticed.
- MCP clients log in again on a `401`. An HTTP API Lambda authorizer can only deny with `403`.
  A REST API authorizer can answer `401`, and its gateway responses can set `WWW-Authenticate`.

## Decision

Before and after:

```mermaid
flowchart LR
    subgraph before["Before"]
        c1["client"] --> f1["Function URL (NONE)"] --> app1["server:<br/>require_auth, JWKS, role check<br/>+ OAuth routes"]
    end
    subgraph after["After"]
        c2["client"] --> g2["API Gateway"]
        g2 -->|"/mcp"| z2["authorizer Lambda:<br/>token + role check"]
        z2 --> g2
        g2 --> app2["server:<br/>no auth on /mcp<br/>+ OAuth routes"]
    end
```

- A **REST API** fronts the server Lambda. `/mcp` has a `REQUEST` Lambda authorizer; the other
  routes (`/healthz`, `/version`, `/bundle/*`, `/.well-known/*`, `/oauth/*`) have none.
- The authorizer is a second binary (`authorizer`) in the same zip, started by
  `lambda/bootstrap` with `LAMBDA_BINARY=authorizer`, on its own function and role. It uses
  the library's `Authorizer`, which holds the former `require_auth` logic: static token, or an
  Entra v2 token with `iss`, `aud`, signature and the `roles` claim. It answers `Unauthorized`
  (`401`), a deny policy (`403`) or an allow policy whose context holds `caller`, `oid` and
  `username`. The gateway caches the answer per `Authorization` header for
  `authorizer_cache_ttl_secs` (default 300).
- Gateway responses add `WWW-Authenticate` with `resource_metadata` to the `401` and
  `error="insufficient_scope"` to the `403`.
- The OAuth routes stay in the server, on their own routes, unauthenticated, as in ADR-0001.
- The Function URL is removed. Only the API may invoke the functions (Lambda permissions).
  The server refuses to start outside Lambda unless `MCP_AUTH_DISABLED=1`, which also needs
  loopback hosts.
- The server reads the caller from the `x-amzn-request-context` header that Lambda Web Adapter
  adds, only to log it. It validates nothing.
- The default `execute-api` URL puts the stage in the path (`/v1/mcp`). `MCP_BASE_PATH`
  (`/<stage>`) is part of every URL the server advertises. A custom domain is optional
  (`domain_name`, `certificate_arn`, `route53_zone_id`): it maps the stage to the root, so
  `MCP_BASE_PATH` is empty and no Rust changes. The `execute-api` endpoint is then disabled by default.
- The server answers the authorization-server metadata also at
  `/.well-known/openid-configuration`, because RFC 8414 discovery for an issuer with a path
  looks outside the stage prefix, where API Gateway has no route.
- The bearer secret is read only by the authorizer; the signing key only by the server.

## Alternatives Considered

### Alternative 1: HTTP API with the native JWT authorizer
- **Pros**: no authorizer code or function; cheaper; no stage prefix on `$default`.
- **Cons**: no `roles` check; a denied request answers `403`, not `401`.
- **Why not**: the owner keeps the `roles` check, and `401` is what clients need to refresh.

### Alternative 2: HTTP API native JWT authorizer plus "Assignment required" in Entra
- **Pros**: no code.
- **Cons**: the setting is manual and unmonitored; switching it off lets any tenant user in.
- **Why not**: moves a security control out of code and out of Terraform.

### Alternative 3: Keep the check in the app
- **Pros**: no change.
- **Cons**: auth code stays on the `/mcp` path, the goal of this change.
- **Why not**: it is the problem this change removes.

### Alternative 4: Require a custom domain
- **Pros**: URLs without a stage prefix; standard metadata discovery.
- **Cons**: needs a domain, an ACM certificate and DNS.
- **Why not**: the owner starts on the default URL. The domain is optional Terraform instead, and
  the base path and the OIDC-style metadata route cover the default URL.

## Consequences

### Positive
- The `/mcp` path has no authentication code. The `/mcp` handler only logs who was let in.
- `401` carries a working `resource_metadata` hint, which the Function URL hid.
- Per-route throttling covers `/oauth/token` (ARCHITECTURE R12).
- The two functions have separate roles and secrets.

### Negative
- **Breaking:** the Function URL and its clients stop working. The new URL is
  `https://<id>.execute-api.<region>.amazonaws.com/<stage>/mcp`. `AppConfig.auth`, `Auth` and
  `require_auth` are gone from the library; `Authorizer` replaces them.
- A removed role assignment stays effective for up to `authorizer_cache_ttl_secs`.
- A JWKS outage makes the authorizer fail, and the gateway answers `500`, not `503`.
- One more function, one more cold start on a token's first request.
- API Gateway costs about $3.50 per million requests.

### Risks
- **Unverified on a deployment** when this ADR was written: a `401` from the authorizer with
  `WWW-Authenticate`, binary `/bundle` responses through `*/*`, and the metadata discovery of
  Claude Code, Copilot CLI and VS Code under a stage prefix. Check each after the first deploy;
  the plan's first task is this spike.
- A deployment that sets `MCP_ALLOWED_HOSTS=*` and the server reachable only through the
  gateway relies on the Lambda permissions staying as they are.
