# ADR-0004: Keep the OAuth pass-through and advertise `offline_access` in both metadata documents

**Date**: 2026-12-11
**Status**: accepted
**Deciders**: Antonio Murgia

Plan: [backlog/done/2026-12-10-entra-refresh-token.md](../../../../backlog/done/2026-12-10-entra-refresh-token.md)

## Context

Entra users logged in again about every hour, because Entra v2 issues a refresh token only when
the authorize `scope` holds `offline_access`
([fact](../../../facts/entra-id/entra-issues-refresh-token-only-with-offline-access.md)).
Commit 2acba23 appends `offline_access` to `scopes_supported` in the protected resource metadata
(PRM) and in the authorization server (AS) metadata. Claude Code, Copilot CLI and VS Code Copilot
then refresh silently. On 2026-12-11 a web review looked for a simpler way, or for one that lets
the server drop the ADR-0001 pass-through.

## Decision

We keep the stateless pass-through (ADR-0001) and list `offline_access` in `scopes_supported` of
both metadata documents. No code changes. The AS listing is the mechanism of MCP 2026-07-28
(SEP-2207). The PRM listing goes against a SHOULD NOT of that spec, and we keep it on purpose.

## Alternatives Considered

### Alternative 1: List `offline_access` only in the AS metadata (SEP-2207 placement)
- **Pros**: matches MCP 2026-07-28 § Refresh Tokens: clients MAY add `offline_access` when the AS
  metadata lists it; servers SHOULD NOT list it in PRM `scopes_supported`. One line.
- **Cons**: Claude Code documents the append only for pinned `oauth.scopes`. Without them it does
  not request the AS `scopes_supported` and lets the MCP server set the scope. This repo's
  `.mcp.json` pins none. Copilot CLI behaviour is undocumented. VS Code 1.142.0+ appends it
  (microsoft/vscode#340542), but open issue microsoft/vscode#342076 asks to limit that.
- **Why not**: the 2026-12-10 check covered only the both-documents variant, and Claude Code may
  depend on the PRM listing. The gain is conformance, not simplicity.

### Alternative 2: PRM points at Entra's `oauth21/2026-08` endpoint, drop the pass-through
- **Pros**: the metadata has S256, `offline_access` and the refresh grant
  ([fact](../../../facts/entra-id/entra-oauth21-endpoint-is-mcp-compatible-authorization-server.md)).
  Most of `src/oauth.rs`, the `resource` stripping and risk R9 go away.
- **Cons**: the App ID URI must equal the server URL on a tenant-verified domain, so CloudFront,
  ACM and DNS go in front of the Function URL and `base_url` changes. Entra CIMD is in public
  preview. Login with pre-registered client IDs, with VS Code and Copilot (first-party, no CIMD)
  and with Claude Code's `resource` derivation (anthropics/claude-code#52871, the `?skills=` query)
  is unverified.
- **Why not**: it trades about 120 lines of tested Rust for new infra and a preview dependency.

### Alternative 3: `ENTRA_SCOPE="api://<id>/skills.read offline_access"`, delete the helper
- **Pros**: no code; the current helper already dedupes this value.
- **Cons**: each deployment must remember it, or the hourly login returns.
- **Why not**: saves about 17 lines and adds a configuration trap.

### Alternative 4: Pin `offline_access` in client configs
- **Pros**: no server change. Claude Code has `oauth.scopes`, Copilot CLI has `oauthScopes`.
- **Cons**: VS Code `mcp.json` has no scopes field. Every user config must match the deployment.
- **Why not**: moves one server line into every user's machine and misses VS Code.

### Alternative 5: PRM points at Entra `/v2.0` with the `api://` App ID URI
- **Pros**: no OAuth routes in the server.
- **Cons**: Claude Code still gets `AADSTS9010010` (anthropics/claude-code#89438, open). The
  `/v2.0` metadata has no `code_challenge_methods_supported`.
- **Why not**: Claude Code cannot log in.

### Alternative 6: Entra token lifetime policy, CAE or sign-in frequency
- **Pros**: no server change.
- **Cons**: lifetime policy caps at 24 h and widens the revocation window. CAE long-lived tokens
  need clients that send the `cp1` capability, and none of the three does. Sign-in frequency can
  only shorten sessions.
- **Why not**: none of them keeps the login alive.

### Alternative 7: A managed or third-party auth front
- **Pros**: no OAuth code in the server.
- **Cons**: AgentCore Gateway points PRM at Entra and hits Alternative 5. Cognito adds a stateful
  IdP and a role-mapping Lambda. agentgateway, Pomerium, FastMCP and Azure APIM or App Service
  add an always-on service or a cloud move. agentgateway's Entra provider does the same
  `resource` stripping as ADR-0001.
- **Why not**: each adds a service or state for what about 120 stateless lines do now.

## Consequences

### Positive
- No change: the setup verified on 2026-12-10 with all three clients stays.
- The decision and the rejected options are recorded, so the review is not redone.

### Negative
- The PRM `scopes_supported` lists `offline_access`, against a SHOULD NOT of MCP 2026-07-28.
- The ADR-0001 workaround and risk R9 stay.

### Risks
- A client change can stop the `offline_access` request, for example a fix for
  microsoft/vscode#342076 that limits the append to Entra hosts. Our AS is the Lambda host.
  Mitigation: listing it in both documents covers clients that read either one; a missing refresh
  token brings back the hourly login, not a failure.
- Revisit when Entra CIMD and `oauth21` reach GA, or when anthropics/claude-code#89438 is fixed.
  Then spike the three clients against `oauth21/2026-08` and supersede ADR-0001 if they pass.

Sources (read 2026-12-11):
https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization,
https://code.claude.com/docs/en/mcp,
https://github.com/microsoft/vscode/pull/340542,
https://github.com/microsoft/vscode/issues/342076,
https://github.com/anthropics/claude-code/issues/89438,
https://learn.microsoft.com/en-us/entra/agent-id/secure-mcp-server-with-entra-id,
https://agentgateway.dev/docs/standalone/main/integrations/auth/entra/
