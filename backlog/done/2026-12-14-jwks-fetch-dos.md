# Rate-limit failed JWKS fetches and stop blocking known keys

Issue: [#59](https://github.com/tmnd1991/serverless-skills/issues/59)

## Goal

A flood of forged RS256 tokens must not cause a flood of JWKS fetches, and a fetch must not delay
a token whose key is already cached. Done means every acceptance criterion below passes as a test.

## Current state

All of it is in `Entra::key()` (`src/entra.rs:114`).

- **First fetch fails:** the cache stays empty and nothing records the failure. Every request with
  an RS256 header, forged or not, starts another fetch of up to 5 s (`UPSTREAM_TIMEOUT`).
- **Lock:** the `keys` mutex is held during the fetch, so a token with a cached key waits up to 5 s
  behind a refetch.
- **Refetch fails:** the first request gets `503`. Later unknown `kid`s get `401` for 5 minutes,
  even after a real key rotation.

The issue also says that a failed fetch drops cached keys. It does not: line 120 puts the keys back
before any `await`, and line 131 returns before `insert`. A test will pin this.

On Lambda an instance handles one request at a time, so the cost there is the repeated fetch: each
forged request occupies one of the 10 reserved instances for up to 5 s. The lock matters when the
server runs outside Lambda.

## Approach

Split the cache state from the fetch.

- `KeyCache` sits behind a `std::sync::Mutex`, locked only for a lookup or a store, never across an
  `await`. It holds the keys and an optional wait (its end and its cause).
- A pure method `KeyCache::lookup(kid, now)` returns an enum:

| State | Result | Response |
|---|---|---|
| `kid` is cached | found | token is checked |
| not cached, wait after a failed fetch | unavailable | `503` |
| not cached, wait after a successful refetch | unknown | `401` |
| not cached, no wait | fetch needed | fetch, then one of the above |

- A separate `tokio::sync::Mutex<()>` allows one fetch at a time. Only requests that need a fetch
  take it. They look up again once they hold it, so waiting requests reuse the previous result.
- A failed fetch keeps the old keys and starts a 30 s wait (new constant). A successful refetch
  starts the existing 5-minute wait. A successful first fetch starts none, as today.
- Waits start when the fetch ends, so a slow timeout does not use them up.

Decided with the owner: the 30 s wait, and `503` instead of `401` during the wait after a failed
refetch.

Rejected:

- 5-minute wait after a failure: one network blip on a new instance blocks its Entra logins for
  5 minutes.
- Answering `503` at once while another request fetches: parallel first logins would fail for no
  reason.
- Running the fetch in a spawned task, so that it survives a client disconnect: more code for a
  case that stays bounded (see Risks).

## Impact

| Component | Impact | Files |
|---|---|---|
| Entra token validation | Cache, lookup and fetch serialisation | `src/entra.rs` |
| `/mcp` responses | Unknown `kid` after a failed refetch: `503` for 30 s, was `401` for 5 minutes | `src/entra.rs` |
| Tests | Unit tests for the lookup; integration tests with a failing and a slow fake JWKS | `src/entra.rs`, `tests/http.rs` |
| Docs | Fetch and retry behaviour | `docs/ARCHITECTURE.md` (§ 3.2, § 3.3, § 6.1), `docs/documents/operations/entra-id.md` |

No change to public Rust signatures, env vars, Terraform or dependencies.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| On an instance with no keys, one failed fetch gives all Entra users `503` for 30 s, even if Entra recovers sooner | Low | Med | Short wait; the static token keeps working |
| A client that disconnects cancels its fetch before a wait starts, so the next request fetches again | Low | Low | Fetches stay one at a time |
| Forged tokens still use up Lambda concurrency without any fetch | Med | Low | Out of scope; each such request is now fast |

## Acceptance criteria

### AC-1: A failed first fetch is rate-limited
**Given** no cached keys and a JWKS endpoint that answers `500`
**When** two RS256 tokens are sent one after the other
**Then** both get `503` and the endpoint sees exactly 1 request

### AC-2: Concurrent requests share one failed fetch
**Given** no cached keys and a JWKS endpoint that answers `500` after a delay
**When** 5 RS256 tokens are sent in parallel
**Then** all get `503` and the endpoint sees exactly 1 request

### AC-3: The server retries 30 s after a failure
**Given** a fetch that failed at time `t`
**When** an uncached `kid` is looked up at `t + 29 s` and at `t + 30 s`
**Then** the results are "unavailable" and "fetch needed"

### AC-4: A failed refetch keeps the cached keys
**Given** `key1` is cached and the JWKS endpoint now answers `500`
**When** a token with unknown `kid` `key2` is sent twice, then a valid `key1` token
**Then** the answers are `503`, `503` and `200`, and the endpoint sees exactly 2 requests in total

### AC-5: A fetch does not delay a cached key
**Given** `key1` is cached and a refetch for `key2` is blocked at the JWKS endpoint
**When** a valid `key1` token is sent
**Then** it gets `200` before the endpoint is released

### AC-6: The successful paths are unchanged
**Given** a working JWKS endpoint
**When** the existing tests `jwks_is_fetched_lazily_and_cached`,
`unknown_kid_triggers_one_rate_limited_refetch` and
`jwks_outage_is_unavailable_but_static_token_works` run
**Then** they pass without edits

## Tasks

- [x] T1 — Extend `FakeEntra` in `tests/http.rs` so that `/keys` can fail, or wait until released.
  Write the failing integration tests. AC-4 also pins behaviour that already works. — AC-1, AC-2, AC-4, AC-5
- [x] T2 — Add `KeyCache::lookup(kid, now)`, its result enum and the 30 s constant, with unit tests
  that pass `now` in. — AC-3
- [x] T3 — Rewrite `Entra::key()` with the short cache lock and the fetch lock (depends on T1, T2). — AC-1, AC-2, AC-4, AC-5, AC-6
- [x] T4 — Update the docs listed under Impact (depends on T3).
- [x] T5 — Run `scripts/check-full.sh`, then move this plan to `backlog/done/` in the pull request
  (depends on T4).

## Out of scope

- Rate limits per client or on `/mcp` as a whole.
- Periodic refresh of cached keys, or removal of keys that Entra revoked.
- The `/oauth/token` pass-through.
