---
name: Claude Code completes the Entra login from a .mcp.json oauth block with clientId and callbackPort
description: The project-file alternative to `claude mcp add --client-id`, verified against the deployed server.
type: reference
verified: 2026-11-29
---

## The fact

With Claude Code 2.1.332, this `.mcp.json` entry logs in through the server's OAuth pass-through
and lists the skills:

```json
"skills": {
  "type": "http",
  "url": "https://<url-id>.lambda-url.<region>.on.aws/mcp?skills=lab-*",
  "oauth": { "clientId": "<client app id>", "callbackPort": 33418 }
}
```

- `clientId` is the public client app, not the API app (`ENTRA_CLIENT_ID`).
- `callbackPort` matches the client app redirect URI `http://localhost:33418/callback`.
- The URL carries a `?skills=` query, while the server advertises `resource = <base>/mcp` without
  it. The login still completes.
- The server ran behind a Lambda Function URL, so the advertised `https://` URLs came from
  `X-Forwarded-Proto`.

## Why it matters

The spike verified only `claude mcp add --client-id … --callback-port …`. This note confirms the
checked-in `.mcp.json` form, including a `?skills=` filter, works with the deployed function.

## How this was verified

2026-11-29: the user deployed PR #20 with the four `entra_*` Terraform variables, added the
`oauth` block above to the repository `.mcp.json`, and reported "It's working" after the Entra
login and listing skills. `claude --version` printed `2.1.332 (Claude Code)`. The `403` case
(user without the role) was not checked.
