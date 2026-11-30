---
name: Claude Code completes the Entra ID login when the server forwards authorize and token requests without resource
description: The verified workaround for Claude Code plus Entra, and the token claims it produces.
type: reference
verified: 2026-11-29
---

## The fact

Setup that works with Claude Code 2.1.332:

- Protected Resource Metadata: `resource = <server>/mcp`, `authorization_servers = [<server>]`.
- `<server>/.well-known/oauth-authorization-server`: `authorization_endpoint = <server>/oauth/authorize`,
  `token_endpoint = <server>/oauth/token`.
- `GET /oauth/authorize`: `302` to `https://login.microsoftonline.com/<tid>/oauth2/v2.0/authorize`
  with every query parameter except `resource`.
- `POST /oauth/token`: forward the form body without `resource` to `.../oauth2/v2.0/token`, return
  Entra's status and body.
- Client registered as a public client (redirect `http://localhost:33418/callback`), added with
  `claude mcp add --transport http --client-id <id> --callback-port 33418 <name> <url>`.

The access token then has `ver = "2.0"`, `iss = https://login.microsoftonline.com/<tid>/v2.0`,
`aud = <api client id>` (GUID, not `api://…`), `scp = "skills.read"`, `roles = ["<app role value>"]`,
`azp = <client app id>`. The app manifest had `requestedAccessTokenVersion = 2`.

## Why it matters

It is the basis of the server's Entra design. Validate `aud` against the GUID, not the App ID URI.

## How this was verified

Spike on 2026-11-29 with `entra_spike.py` stub: stub logged `token params` without `resource`,
then `POST /mcp` with a bearer token whose decoded claims matched the list above.
