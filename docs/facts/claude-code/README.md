# Claude Code

Verified behaviour of Claude Code as an MCP client (OAuth, discovery, config).

Belongs here: client-side behaviour that shapes how this server must answer.
Does not belong here: MCP spec text (link to the spec), Entra ID behaviour (`../entra-id/`).

## Notes

- [claude-code-does-not-discover-entra-oauth-metadata.md](claude-code-does-not-discover-entra-oauth-metadata.md) — why login goes to `login.microsoftonline.com/authorize` (404)
- [claude-code-caches-oauth-endpoints-per-server-name.md](claude-code-caches-oauth-endpoints-per-server-name.md) — metadata changes ignored after a failed login
- [claude-code-requires-resource-to-match-server-url.md](claude-code-requires-resource-to-match-server-url.md) — why `resource` cannot be set to `api://…`
- [claude-code-mcp-json-oauth-block-completes-entra-login.md](claude-code-mcp-json-oauth-block-completes-entra-login.md) — `.mcp.json` keys for the Entra login; `?skills=` still works
