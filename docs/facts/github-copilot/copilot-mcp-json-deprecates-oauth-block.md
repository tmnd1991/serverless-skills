---
name: VS Code GitHub Copilot reads the Claude Code oauth block in .mcp.json but marks it deprecated in favour of oauthClientId and auth.redirectPort
description: Lets one .mcp.json serve both Claude Code and Copilot without deprecation warnings breaking either.
type: reference
verified: 2026-11-29
---

## The fact

In a server entry of `.mcp.json`, VS Code GitHub Copilot accepts the Claude Code keys
`oauth.clientId` and `oauth.callbackPort`, but reports them as deprecated. It suggests
`oauthClientId` (client app ID) and `auth.redirectPort` (callback port) instead. An entry with
both sets logs in to the deployed skills server with Entra from both Copilot and Claude Code, and
both can use the skills:

```json
"oauth": { "clientId": "<client app id>", "callbackPort": 33418 },
"oauthClientId": "<client app id>",
"auth": { "redirectPort": 33418 }
```

Copilot still uses a random `http://127.0.0.1:<port>/` redirect URI at sign-in; see
[the Entra loopback fact](../entra-id/entra-ignores-port-of-127-0-0-1-loopback-redirect-uri.md).

## Why it matters

One `.mcp.json` serves both clients. The Copilot keys do not break the Claude Code login, but the
Claude Code login is verified only with the `oauth` block present
([fact](../claude-code/claude-code-mcp-json-oauth-block-completes-entra-login.md)). Keep it rather
than replacing it to silence the deprecation warning.

## How this was verified

2026-11-29, user statements: "copilot supports the same claude keys but they are deprecated, it
suggests to use the new ones (oauthClientId, auth.redirectPort) so I put all of them" and "skills
from the server work in copilot" with the repository `.mcp.json` of commit `00b70e1`. With the
same file, the user confirmed "claude code still works".
