# Keep Entra logins alive with a refresh token (`offline_access`)

## Goal

Users of Claude Code and GitHub Copilot logged in with Entra ID must log in again in the browser about every hour. Make the MCP
client receive a refresh token, so it renews the access token silently and the user logs in once.
Done when a client stays connected past the access-token `exp` without a new browser login.

## Current state

- `src/oauth.rs`: both metadata documents advertise `"scopes_supported": [ENTRA_SCOPE]` only
  (`protected_resource`, `authorization_server`). `grant_types_supported` already lists
  `refresh_token`, and `/oauth/token` already forwards any grant to Entra unchanged except
  `resource` (ADR-0001).
- Entra v2 issues a refresh token only when the authorize request asks for `offline_access`.
  Without it the session lasts one access token: 60-90 minutes. This matches the symptom
  reported by the user (new login about every hour).
- No KB fact records which scopes Claude Code or Copilot put in the authorize request, nor that
  Entra returns a refresh token through the pass-through.
- `tests/http.rs:536` and the authorization-server metadata test assert
  `scopes_supported == [SCOPE]`.
- `docs/ARCHITECTURE.md` § Token lifecycle says tokens are "refreshed by Entra through the
  `/oauth/token` pass-through", which is not true today.

## Approach

Append `offline_access` to `scopes_supported` in both metadata documents. Clients that build the
authorize `scope` from `scopes_supported` then ask for it, and Entra returns a refresh token
through the existing pass-through. No new config key; `ENTRA_SCOPE` is unchanged. If
`ENTRA_SCOPE` already holds `offline_access`, it is not listed twice.

Rejected (user decision, 2026-12-10):

- **Add `offline_access` in `/oauth/authorize`**: works whatever the client asks, but the server
  rewrites the client's request and breaks ADR-0001's "only `resource` is stripped" contract.
- **Entra token lifetime policy**: no server change, but caps at 24 h, needs tenant admin
  rights through Graph, and delays role revocation until `exp`.

## Impact

| Component | Impact | Files |
|---|---|---|
| OAuth metadata (public contract) | `scopes_supported` gains `offline_access`. Additive. | `src/oauth.rs` |
| Tests | Metadata tests expect the new list; new test for the duplicate case. | `tests/http.rs` |
| Docs | Token lifecycle, README Entra setup, new fact from the spike. | `docs/ARCHITECTURE.md`, `README.md`, `docs/facts/` |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| The client ignores `scopes_supported` and asks only for its own scope, so no refresh token arrives. | Med | High | T1 spike verifies before any code. If it fails, stop and revisit the approach. |
| The tenant blocks user consent for `offline_access`, so login fails with a consent error. | Low | Med | Spike checks it; README documents admin consent if needed. |
| Conditional Access sign-in frequency forces re-login anyway. | Low | Med | Out of server control; README notes it. |
| A refresh token is a long-lived credential on the user's machine. | Certain | Med | Revocation stays the role assignment plus Entra's refresh-token revocation; ARCHITECTURE records it. |

## Acceptance criteria

### AC-1: Protected resource metadata advertises `offline_access`
**Given** Entra is configured with `ENTRA_SCOPE=api://<id>/skills.read`
**When** a client calls `GET /.well-known/oauth-protected-resource`
**Then** `scopes_supported` equals `["api://<id>/skills.read", "offline_access"]`

### AC-2: Authorization server metadata advertises `offline_access`
**Given** the same config
**When** a client calls `GET /.well-known/oauth-authorization-server`
**Then** `scopes_supported` equals `["api://<id>/skills.read", "offline_access"]`

### AC-3: No duplicate when `ENTRA_SCOPE` already contains it
**Given** `ENTRA_SCOPE` holds `offline_access` (as the whole value or one of space-separated values)
**When** either metadata document is served
**Then** `offline_access` appears exactly once in `scopes_supported`

### AC-4: The client refreshes without a browser login (manual, recorded as a fact)
**Given** a deployed server and Claude Code, GitHub Copilot CLI or VS Code GitHub Copilot logged in through Entra
**When** the access token passes `exp`
**Then** the next `/mcp` call succeeds after a `POST /oauth/token` with `grant_type=refresh_token`, and no browser window opens

### AC-5: Static token unchanged
**Given** `MCP_BEARER_TOKEN` only, no `ENTRA_*`
**When** the server starts
**Then** the OAuth routes stay unmounted, as today

## Tasks

- [x] T1 — Spike (blocking): serve metadata with `offline_access` from a local build, log in with Claude Code and with GitHub Copilot, confirm for each the authorize `scope` contains it and the token response holds `refresh_token`. Write the fact under `docs/facts/`. — satisfies AC-4
- [x] T2 — Failing tests for AC-1, AC-2, AC-3 in `tests/http.rs` (depends on T1) — satisfies AC-1, AC-2, AC-3
- [x] T3 — Build `scopes_supported` once in `src/oauth.rs` from `ENTRA_SCOPE` plus `offline_access` without duplicates (depends on T2) — satisfies AC-1, AC-2, AC-3, AC-5
- [x] T4 — Update `docs/ARCHITECTURE.md` § Token lifecycle and README § Entra ID (consent, session length) (depends on T1) — satisfies AC-4
- [x] T5 — Deploy and repeat AC-4 against the Lambda (depends on T3)

## Out of scope

- Changing the `/oauth/authorize` or `/oauth/token` pass-through.
- Entra token lifetime or Conditional Access policies.
