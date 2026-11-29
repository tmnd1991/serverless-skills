---
name: Claude Code does not discover Entra ID OAuth metadata from the v2 issuer URL
description: Explains why Protected Resource Metadata cannot point straight at Entra, and the 404 it causes.
type: gotcha
verified: 2026-11-29
---

## The fact

With Protected Resource Metadata `authorization_servers = ["https://login.microsoftonline.com/<tid>/v2.0"]`,
Claude Code 2.1.332 sends the browser to `https://login.microsoftonline.com/authorize?...`, which
returns 404. The real endpoint is `https://login.microsoftonline.com/<tid>/oauth2/v2.0/authorize`.
Entra publishes its metadata only at `<issuer>/.well-known/openid-configuration`.

## Why it matters

The server must serve its own `/.well-known/oauth-authorization-server` that lists Entra's (or the
server's pass-through) endpoints, and name itself in `authorization_servers`.

## How this was verified

Spike on 2026-11-29: local stub serving the metadata above; the browser opened the 404 URL quoted
above. Serving `/.well-known/oauth-authorization-server` from the stub made Claude Code fetch it
(stub log: `GET /.well-known/oauth-authorization-server` 200) and use its endpoints.
