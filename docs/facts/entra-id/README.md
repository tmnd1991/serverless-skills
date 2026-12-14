# Entra ID

Verified behaviour of Microsoft Entra ID as the authorization server for `/mcp`.

Belongs here: Entra token, endpoint and app-registration behaviour.
Does not belong here: Claude Code behaviour (`../claude-code/`), setup steps (`../../documents/operations/entra-id.md`).

## Notes

- [entra-rejects-mcp-resource-parameter.md](entra-rejects-mcp-resource-parameter.md) — `AADSTS9010010` when `resource` is the server URL
- [entra-login-works-through-resource-stripping-pass-through.md](entra-login-works-through-resource-stripping-pass-through.md) — the workaround that works, and the token claims it yields
- [entra-app-role-value-cannot-equal-scope-value.md](entra-app-role-value-cannot-equal-scope-value.md) — "It contains duplicate value" when creating an app role
- [entra-ignores-port-of-127-0-0-1-loopback-redirect-uri.md](entra-ignores-port-of-127-0-0-1-loopback-redirect-uri.md) — `AADSTS50011` from clients with a random loopback port
- [entra-issues-refresh-token-only-with-offline-access.md](entra-issues-refresh-token-only-with-offline-access.md) — no `refresh_token`, so an hourly login, without `offline_access`
- [entra-oauth21-endpoint-is-mcp-compatible-authorization-server.md](entra-oauth21-endpoint-is-mcp-compatible-authorization-server.md) — the Entra endpoint that could replace the pass-through
