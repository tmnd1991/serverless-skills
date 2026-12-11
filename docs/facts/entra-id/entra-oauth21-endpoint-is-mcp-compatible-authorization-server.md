---
name: Entra's oauth21/2026-08 endpoint publishes MCP-compatible authorization server metadata
description: The Entra endpoint that could replace the /oauth pass-through, and what its metadata has that /v2.0 lacks.
type: reference
verified: 2026-12-11
---

## The fact

`https://login.microsoftonline.com/<tenant>/oauth21/2026-08` is an Entra authorization server
whose metadata answers both at `<issuer>/.well-known/openid-configuration` and at the RFC 8414
path-insertion URL `https://login.microsoftonline.com/.well-known/oauth-authorization-server/<tenant>/oauth21/2026-08`
(HTTP 200). Its metadata holds:

- `issuer`: `https://login.microsoftonline.com/<tenant>/oauth21/2026-08`
- `authorization_endpoint` / `token_endpoint`: `<issuer>/authorize`, `<issuer>/token`
- `code_challenge_methods_supported`: `["plain", "S256"]`
- `grant_types_supported` includes `authorization_code` and `refresh_token`
- `scopes_supported`: `["openid", "profile", "email", "offline_access"]`
- `client_id_metadata_document_supported`: `true`

The classic `<tenant>/v2.0` metadata has no `code_challenge_methods_supported`.

Microsoft's MCP guide pairs this endpoint with an API app whose Application ID URI equals the MCP
server URL, so the client's `resource=<server URL>` matches the scope. An `https://` App ID URI
needs a tenant-verified domain. Entra's Client ID Metadata Document (CIMD) support is in public
preview.

## Why it matters

It is the only option found that removes the `/oauth/authorize` and `/oauth/token` pass-through
(ADR-0001) and the `offline_access` code (ADR-0004). It needs a custom domain in front of the
Lambda Function URL, so the `*.lambda-url.<region>.on.aws` host cannot be the App ID URI.

## How this was verified

2026-12-11: `curl https://login.microsoftonline.com/organizations/oauth21/2026-08/.well-known/openid-configuration`
returned the values above; `curl -w '%{http_code}'` on the RFC 8414 path-insertion URL returned
`200`; the `organizations/v2.0` metadata returned no `code_challenge_methods_supported`.
Docs read the same day:
https://learn.microsoft.com/en-us/entra/agent-id/secure-mcp-server-with-entra-id,
https://learn.microsoft.com/en-us/entra/agent-id/client-id-metadata-documents,
https://learn.microsoft.com/en-us/entra/identity-platform/identifier-uri-restrictions.
Not verified: login with Claude Code, Copilot CLI or VS Code against this endpoint.
