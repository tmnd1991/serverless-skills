# Restrict the /oauth/token relay to the login grants

Issue: [#58](https://github.com/tmnd1991/serverless-skills/issues/58)

## Goal

The open `/oauth/token` route must forward to Entra only what an MCP login needs: two grants and
seven form fields. Done means every acceptance criterion below passes as a test.

## Current state

- `token()` (`src/oauth.rs`) forwards any body up to 16 KiB to the tenant's token endpoint. It
  removes only `resource`.
- So the route also relays `grant_type=password`, `client_credentials` and `device_code`. Anyone can
  guess passwords or client secrets against the tenant from the Lambda's IP address.
- The authorization-server metadata already advertises only `authorization_code` and
  `refresh_token`, with no client authentication.
- `authorize()` only answers `302`. The browser calls Entra, not the Lambda, so the issue's
  throttling concern does not apply to `/oauth/authorize`.
- `reserved_concurrency` (default 10) is the only limit on load.

## Approach

Replace `strip_resource` in `token()` with a pure function that takes the form body and returns
either the form to forward or an OAuth error code. `authorize()` keeps `strip_resource`.

| Form | Result |
|---|---|
| No `grant_type` | `400`, `{"error":"invalid_request"}`, no call to Entra |
| Any `grant_type` other than `authorization_code` or `refresh_token` | `400`, `{"error":"unsupported_grant_type"}`, no call to Entra |
| Otherwise | Forward only `grant_type`, `code`, `code_verifier`, `refresh_token`, `client_id`, `redirect_uri` and `scope` |

- Kept pairs stay byte for byte and in order, as today. Other fields are dropped silently.
- Names and `grant_type` values are compared without percent-decoding. An encoded name such as
  `grant%5Ftype` is not in the list, so it is dropped and cannot bypass the check.
- Every `grant_type` in the form is checked, so a duplicate cannot hide a second grant.

Decided with the owner:

- No rate limit. The remaining load is an accepted risk.
- Breaking clients that use other grants or client authentication is acceptable.
- Extra fields are dropped, not rejected, so a client that adds a harmless field still logs in.

Rejected:

- In-memory limit per instance: it caps calls to Entra, but one attacker can use up the shared cap
  and block real logins.
- CloudFront and WAF: real per-IP limits, but new infrastructure, a monthly cost and a new public
  URL for every client.
- Restricting `client_id`: the server does not know the client app ID, and that ID is public.

## Impact

| Component | Impact | Files |
|---|---|---|
| OAuth pass-through | **Breaking:** other grants get `400`; fields outside the list, such as `client_secret`, are not forwarded | `src/oauth.rs` |
| Tests | Unit tests for the new function; integration tests for the route | `src/oauth.rs`, `tests/http.rs` |
| Docs | Accepted grants and fields; accepted risk | `docs/ARCHITECTURE.md` (§ 3.1, § 3.2, § 3.3, § 6.1, § 8), `docs/documents/operations/entra-id.md` |
| ADR-0001 | Decision and risk text on `/oauth/token` | `docs/documents/architecture/adr/0001-entra-id-auth-via-oauth-pass-through.md` |

No change to public Rust signatures, env vars, Terraform or dependencies.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| A client needs a form field that is not in the list | Low | High: its login fails | Check login and refresh with Claude Code and Copilot after the deploy |
| A flood of well-formed requests with fake codes makes Entra throttle the Lambda's IP address | Low | Med: Entra logins and refreshes fail | Accepted. `reserved_concurrency` bounds the load; the static token keeps working |

## Acceptance criteria

### AC-1: Only the listed fields are forwarded
**Given** a server with Entra configured
**When** a form holds the seven listed fields plus `resource`, `client_secret`, `client_assertion`, `username` and `password`, with `grant_type=authorization_code`
**Then** Entra receives exactly the seven listed pairs, byte for byte and in order

### AC-2: A refresh is forwarded
**Given** a server with Entra configured
**When** `grant_type=refresh_token&refresh_token=r&client_id=c&scope=s` is posted
**Then** the answer is `200` and Entra receives the same form

### AC-3: Other grants are rejected without a call to Entra
**Given** a token endpoint that is unreachable, so that a forwarded request gets `502`
**When** a form with `grant_type` `password`, `client_credentials` or `urn:ietf:params:oauth:grant-type:device_code` is posted
**Then** the answer is `400` with `Content-Type: application/json` and body `{"error":"unsupported_grant_type"}`

### AC-4: A missing grant is rejected without a call to Entra
**Given** the same unreachable token endpoint
**When** an empty body, `code=k` or `grant%5Ftype=password` is posted
**Then** the answer is `400` with body `{"error":"invalid_request"}`

### AC-5: A duplicate cannot hide a grant
**Given** the same unreachable token endpoint
**When** `grant_type=authorization_code&grant_type=password` is posted, in either order
**Then** the answer is `400` with body `{"error":"unsupported_grant_type"}`

### AC-6: Existing behaviour is unchanged
**Given** the existing tests `authorize_redirects_to_entra_without_resource`,
`token_requests_are_forwarded_without_resource` and
`token_errors_are_relayed_and_outages_answer_bad_gateway`
**When** they run
**Then** they pass without edits

## Tasks

- [x] T1 — Write the failing integration tests in `tests/http.rs`. — AC-1 to AC-5
- [x] T2 — Add the pure function with its unit tests and use it in `token()` (depends on T1). — AC-1 to AC-6
- [x] T3 — Update `docs/ARCHITECTURE.md` and `entra-id.md`. Add the accepted throttling risk to § 8 (depends on T2).
- [x] T4 — Update ADR-0001 with the `lab-architecture-decision-records` skill. Approval of this plan covers the edit (depends on T2).
- [x] T5 — Run `scripts/check-full.sh`, then move this plan to `backlog/done/` in the pull request (depends on T3, T4).

After the deploy, the owner checks login and refresh with Claude Code and Copilot.

## Out of scope

- Rate limiting, CloudFront and WAF.
- Any change to `/oauth/authorize`.
- A check of `client_id`, `redirect_uri` or `scope` values.
