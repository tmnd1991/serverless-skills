---
name: Entra issues a refresh token through the pass-through only when the scope includes offline_access
description: Without offline_access the login lasts one access token, about one hour; with it the client refreshes silently.
type: reference
verified: 2026-12-10
---

## The fact

An authorization-code login through `/oauth/authorize` and `/oauth/token` with
`scope=api://<api client id>/skills.read offline_access` returns `access_token`, `expires_in`,
`ext_expires_in`, `refresh_token`, `scope` and `token_type`. A `grant_type=refresh_token` request
through `/oauth/token` with that refresh token returns a new access token and a new refresh token,
with no browser step. `expires_in` was 3795 s after login and 3977 s after refresh. The returned
`scope` lists only the API scope, not `offline_access`.

Without `offline_access` Entra v2 returns no refresh token, so the user logs in again when the
access token expires.

## Why it matters

The server advertises `offline_access` in `scopes_supported` so that MCP clients ask for it.
A client that does not ask for it gets an hourly browser login.

## How this was verified

2026-12-10: a Python PKCE client (public client app, redirect `http://127.0.0.1:<port>/`) logged in
against the deployed server at commit `a4801c552b9f-dirty`, whose metadata listed
`offline_access`. The script printed the response keys above, `refresh_token: True` for both
grants, and the access token from the refresh passed `/mcp` authentication (`400`, not `401`,
for a malformed request body).

2026-12-10: with the metadata above, the user logged in from Claude Code, GitHub Copilot CLI and
VS Code GitHub Copilot, checked that each authorize request asked for `offline_access`, and
reported "everything works as expected".
