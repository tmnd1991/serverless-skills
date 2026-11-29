---
name: Claude Code keeps OAuth endpoints from an earlier login attempt for the same server name
description: Saves a debugging loop when changed OAuth metadata seems to be ignored.
type: gotcha
verified: 2026-11-29
---

## The fact

Claude Code 2.1.332 re-fetched updated authorization-server metadata but still opened the
authorize endpoint from the first, failed attempt. Removing the server and adding it under a new
name (`claude mcp add ... entra-spike2 ...`) made it use the new endpoints.

## Why it matters

When testing metadata changes, re-add the server under a new name, or the test shows stale behaviour.

## How this was verified

Spike on 2026-11-29: stub metadata fetched with `curl` showed the new `authorization_endpoint`,
while the browser still opened `https://login.microsoftonline.com/authorize`. Re-adding as
`entra-spike2` opened the new endpoint.
