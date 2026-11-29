---
name: Claude Code refuses Protected Resource Metadata whose resource differs from the server URL
description: Rules out fixing Entra AADSTS9010010 by advertising resource = api://<client id>.
type: gotcha
verified: 2026-11-29
---

## The fact

With Protected Resource Metadata `resource = "api://<api client id>"` for a server at
`http://localhost:8000/mcp`, Claude Code 2.1.332 stops before opening the browser with an error
about the resource not matching the server URL. It sends `resource=<server URL>` in the authorize
request otherwise.

## Why it matters

Together with [Entra rejecting that resource](../entra-id/entra-rejects-mcp-resource-parameter.md),
the client and Entra cannot talk directly; the server needs a pass-through.

## How this was verified

Spike on 2026-11-29: the user confirmed this outcome ("we are in the second possible outcome",
the outcome described as Claude Code refusing before opening the browser). Exact error text not recorded.
