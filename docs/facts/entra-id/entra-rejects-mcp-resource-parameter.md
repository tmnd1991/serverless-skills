---
name: Entra ID v2 rejects an authorize request whose resource parameter differs from the scope's resource
description: Explains AADSTS9010010 from MCP clients that send RFC 8707 resource = server URL.
type: gotcha
verified: 2026-11-29
---

## The fact

An authorize request to `https://login.microsoftonline.com/<tid>/oauth2/v2.0/authorize` with
`scope=api://<api client id>/skills.read` and `resource=http://localhost:8000/mcp` fails with:
`invalid_target: AADSTS9010010: The resource parameter provided in the request doesn't match with the requested scopes.`

## Why it matters

MCP clients send `resource=<server URL>` (RFC 8707). Entra accepts the request only without it,
see [the pass-through](entra-login-works-through-resource-stripping-pass-through.md).

## How this was verified

Spike on 2026-11-29 with Claude Code 2.1.332: error page shown in the browser, quoted above.
