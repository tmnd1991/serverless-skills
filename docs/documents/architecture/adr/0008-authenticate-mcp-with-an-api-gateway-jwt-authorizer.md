# ADR-0008: Authenticate `/mcp` with an API Gateway HTTP API and its JWT authorizer

**Date**: 2026-12-19
**Status**: accepted
**Amends**: ADR-0001 (where the token is validated), ADR-0007 (no bearer secret)
**Supersedes**: the Function URL assumption of ADR-0001
**Deciders**: Antonio Murgia

Plan: [backlog/2026-12-19-api-gateway-auth.md](../../../../backlog/2026-12-19-api-gateway-auth.md)

## Context

The Lambda sat behind a Function URL with auth `NONE`, and the Rust server did all the
authentication: `src/auth.rs` accepted a static bearer token or an Entra v2 token, and
`src/entra.rs` checked the signature against a lazily fetched JWKS, `iss`, `aud` and the `roles`
claim. That code is security-critical, it adds `jsonwebtoken` to the binary, and the
`/mcp` path can run it only after the Lambda has started. A request without a token still cost an
invocation. The Function URL also has no throttling, so `/oauth/token` stayed open to floods
(ARCHITECTURE R12), and it renames `WWW-Authenticate`
([fact](../../../facts/aws-lambda/function-url-remaps-www-authenticate-header.md)).

API Gateway can check a JWT before it invokes the Lambda. The owner decided to move the check
there, to drop the static token, and to restrict users through Entra instead of an app role.

## Decision

We put an API Gateway **HTTP API** in front of the same Lambda and remove the Function URL.

- The HTTP API has a native JWT authorizer on `ANY /mcp`. It reads `Authorization`, fetches the
  signing keys from the Entra v2 issuer, and checks signature, `iss`, `aud`, `exp` and `nbf`. The
  issuer is `https://login.microsoftonline.com/<tenant>/v2.0` and the audience is `entra_client_id`.
  There is no authorizer Lambda.
- The route requires at least one scope from `entra_scope`, in the short form that Entra puts in
  the `scp` claim. The gateway answers `401` for a missing or invalid token and `403` for a missing
  scope, and does not invoke the Lambda.
- The `roles` claim and the `Skills.Reader` app role are no longer used. Who may log in is decided
  by "Assignment required" on the Entra enterprise application: Entra issues no token to an
  unassigned user. This setting is made by hand and must stay on.
- The static bearer token is dropped, because the JWT authorizer accepts only JWTs. The bundle
  signing key stays in Secrets Manager and `lambda/bootstrap` still loads it.
- The OAuth pass-through of ADR-0001 stays in the same Lambda, with its own routes
  (`/.well-known/*`, `/oauth/authorize`, `/oauth/token`), all without an authorizer. Only the
  place of token validation changes.
- There is no `$default` route. Every route is listed, so an unlisted path gets `404` from the
  gateway. The Lambda accepts invocations only from the API's execution ARN.
- The `$default` stage adds no path prefix, so the server needs no base path setting. Stage-wide
  rate and burst limits apply to every route.
- `cargo run` has no gateway. The app starts without authentication only with `MCP_AUTH_DISABLED`,
  bound to loopback, and never on Lambda.

## Alternatives Considered

### Alternative 1: REST API with a Lambda authorizer
- **Pros**: the authorizer can run any check, including the `roles` claim; REST API has usage plans.
- **Cons**: REST API has no native JWT authorizer, so we would keep custom validation code in a
  second Lambda and a second binary. It serves the API under a stage path prefix, which the server
  would have to know, and `/bundle` would need binary media types.
- **Why not**: it moves the code instead of removing it.

### Alternative 2: Keep the roles check in a Lambda authorizer on an HTTP API
- **Pros**: keeps the app role as the access rule.
- **Cons**: the same second function and binary as Alternative 1, with a cache TTL to tune, only to
  check one claim.
- **Why not**: "Assignment required" gives the same per-user restriction in Entra with no code.

### Alternative 3: Keep validating in the app and put only the gateway in front
- **Pros**: no change to the Rust code.
- **Cons**: every unauthenticated request still invokes the Lambda, and the validation code and its
  two dependencies stay.
- **Why not**: it keeps the cost that motivated the change.

### Alternative 4: Keep the Function URL and add a separate gateway
- **Pros**: a gradual migration.
- **Cons**: the Function URL would be a way around the gateway.
- **Why not**: the design has no bypass. The Function URL is removed.

## Consequences

### Positive
- The `/mcp` request path has no authentication code, and the binary loses `jsonwebtoken`
  and the JWKS fetch. `subtle` stays for the bundle signature check.
- A request without a valid token never invokes the Lambda.
- Stage throttling covers every route and closes part of ARCHITECTURE R12 for `/oauth/token`.
- No static secret is left to leak or rotate.

### Negative
- **Breaking:** library users lose `AppConfig.auth`, `Auth` and `BearerToken`. Operators lose
  `MCP_BEARER_TOKEN` and the static-token clients. Entra becomes required: `entra_tenant_id`,
  `entra_client_id` and `entra_scope` have no default.
- **Breaking:** the Function URL is replaced by the API URL, so every client needs the new URL.
- Authorization is a scope plus "Assignment required". A scope is granted by consent, so a tenant
  user can obtain a token only while the setting is on. Terraform cannot enforce it.
- The gateway writes the `401` and `403` responses. It cannot carry `resource_metadata`, so clients
  must find the login through `/.well-known/oauth-protected-resource`, as they do today.
- HTTP API limits apply: 30 s integration timeout and a 10 MB payload.

### Risks
- A client may not refresh on a `401` without `resource_metadata`. The plan's task T1 checks the
  gateway's `401` and `403` bodies and headers, binary `/bundle` responses, and login and refresh
  with Claude Code, Copilot CLI and VS Code. Until it is done, these facts are unverified.
- Someone switches "Assignment required" off, and any tenant user who consents gets in.
  Mitigation: the Entra setup guide lists it as required.
- The `scp` short name differs from the configured scope, so every call gets `403`.
  Mitigation: Terraform derives it from `entra_scope`.
- The app is reachable around the gateway. Mitigation: the Lambda permission names the API ARN,
  routes fail closed, and the app refuses to start off Lambda without `MCP_AUTH_DISABLED`.
