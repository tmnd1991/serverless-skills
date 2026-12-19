---
name: Claude Code rejects an openid-configuration document that lacks the OIDC required fields
description: Explains the login redirect to `/authorize` at the origin root when the issuer has a path, such as an API Gateway stage.
type: gotcha
verified: 2026-12-19
---

## The fact

For an issuer with a path (`https://<api>.execute-api.<region>.amazonaws.com/v1`), the MCP SDK
tries the authorization-server metadata at, in order:

1. `/.well-known/oauth-authorization-server/v1`
2. `/.well-known/openid-configuration/v1`
3. `/v1/.well-known/openid-configuration`

It skips any `4xx` answer. It parses the third URL with the OIDC Discovery schema, which requires
`jwks_uri`, `subject_types_supported` and `id_token_signing_alg_values_supported`. If the document
lacks them, Claude Code 2.1.352 logs `ZodError dialing …/v1/mcp`. It then saves the origin as the
authorization server and sends the browser to `https://<api>…amazonaws.com/authorize`. With no route
there, API Gateway answers `403 {"message":"Forbidden"}`.

## Why it matters

On the default `execute-api` URL, the first two URLs are outside the stage, and the gateway cannot
serve them. The server must answer `/.well-known/openid-configuration` under the stage with a document
that also passes the OIDC schema (`src/oauth.rs`). With a custom domain mapped at the root, the issuer
has no path and the first URL, `/.well-known/oauth-authorization-server`, answers.

## How this was verified

2026-12-19: Claude Code MCP log (`~/Library/Caches/claude-cli-nodejs/<project>/mcp-logs-skills/`)
showed the `ZodError` and `Saving discovery state (authServer: https://<api>…amazonaws.com/)`.
`curl` gave `403` for the first two URLs and `200` for the third. Discovery order and the required
fields come from `@modelcontextprotocol/sdk` 1.32.3, `dist/esm/client/auth.js` and
`dist/esm/shared/auth.js` (`OpenIdProviderMetadataSchema`). The fixed server has not yet been
verified with a real login.
