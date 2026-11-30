---
name: Entra matches a registered http://127.0.0.1/ redirect URI for any port
description: One redirect URI covers clients that pick a random loopback port, such as VS Code GitHub Copilot.
type: reference
verified: 2026-11-29
---

## The fact

On a public client app (*Mobile and desktop applications*), the registered redirect URI
`http://127.0.0.1/` accepts runtime redirect URIs such as `http://127.0.0.1:51901/`. The port is
ignored; the host and path must match. Without that entry the login fails with
`AADSTS50011: The redirect URI 'http://127.0.0.1:<port>/' specified in the request does not match
the redirect URIs configured for the application`.

The Azure portal can reject `http` loopback URIs; `az ad app update --public-client-redirect-uris`
sets them. The flag replaces the whole list.

## Why it matters

VS Code GitHub Copilot picks a new loopback port on each login, so a URI with a fixed port never
matches. Microsoft's [redirect URI page](https://learn.microsoft.com/en-us/entra/identity-platform/reply-url)
states the port rule only for `localhost`; this note confirms it for `127.0.0.1`.

## How this was verified

2026-11-29: Copilot failed with `AADSTS50011` for `http://127.0.0.1:33418/` and then for
`http://127.0.0.1:51901/`. After
`az ad app update --id <client app id> --public-client-redirect-uris "http://localhost:33418/callback" "http://127.0.0.1/"`,
`az ad app show --id <client app id> --query publicClient.redirectUris` listed both URIs, and the
user reported "ok now sign-in works".
