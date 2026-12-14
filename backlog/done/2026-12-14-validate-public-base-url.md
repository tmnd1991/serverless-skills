# Validate the public base URL and pin the allowed host

Issues: [#56](https://github.com/tmnd1991/serverless-skills/issues/56),
[#12](https://github.com/tmnd1991/serverless-skills/issues/12)

## Goal

No request header may put shell syntax, or a host outside `MCP_ALLOWED_HOSTS`, into a URL that the
server hands out: the bundle download command, the OAuth metadata and the `401` challenge. The next
deploy from GitHub Actions pins `allowed_hosts` to the Function URL host without manual setup. Done
means AC-1 to AC-11 pass as tests and AC-12 passes by hand after the deploy.

## Current state

`base_url()` (`src/http.rs:6`) joins `X-Forwarded-Proto` and `Host` without any check. It has four
callers: `bundle_command` (`src/lib.rs`), `unauthorized` (`src/auth.rs`, through
`resource_metadata_url`) and the two metadata handlers (`src/oauth.rs`).

Reproduced on 2026-12-14 against a local server with `MCP_ALLOWED_HOSTS=*`:

| Request | Result |
|---|---|
| `bundle://scripted`, `X-Forwarded-Proto: $(id)https` | `curl ... "$(id)https://example.test/bundle/...` |
| `bundle://scripted`, `Host: a$(id).test` | `curl ... "https://a$(id).test/bundle/...` |
| `bundle://scripted`, `Host: evil.test` | signed link to `evil.test` |
| `bundle://scripted`, `Host: a";id;".test` | `400` from rmcp |
| `/.well-known/oauth-protected-resource`, same host | the host is in the metadata |
| `POST /mcp` without a token, `X-Forwarded-Proto: x"y` | the quote breaks `resource_metadata="..."` |

- rmcp checks `Host` only on `/mcp`, only after authentication, and accepts `$`, `(` and `)`. It
  never looks at `X-Forwarded-Proto`.
- The OAuth metadata and the `401` ignore `MCP_ALLOWED_HOSTS`. ADR 0001 says that pinning
  `allowed_hosts` closes this risk. Today it does not.
- `deploy.yml` sets no `allowed_hosts`, so every deploy writes `*`. The function cannot reference its
  own URL in Terraform (dependency cycle), but the URL is in the state after the first apply, and
  `scripts/deploy.sh` already reads it there.

An attacker must control the headers of the request that the victim's client sends. A caller who
forges its own headers harms only itself (ADR 0002).

## Approach

Parse both headers once, at the boundary, into a `BaseUrl` newtype in `src/http.rs`. Only a
validated `BaseUrl` can reach the code that builds URLs.

- A middleware wraps `/mcp` and the three metadata paths. It stores the `BaseUrl` in the request
  extensions, as `require_auth` does with `Caller`. The four callers read it from there.
- On `/mcp` it runs before `require_auth`, because the `401` needs the URL.
- **Scheme:** exactly `http` or `https`. A missing header means `http`, as today.
- **Host:** a name of ASCII letters, digits, `-`, `_` and `.`, an IPv4 address, or an IPv6 address
  in brackets, then an optional port from 0 to 65535. `_` is safe in a shell and occurs in container names.
- **Allowlist:** same rules as rmcp: case-insensitive, an entry without a port matches any port, an
  entry with a port matches only that port.
- **Answers:** same codes as rmcp: `400` for a missing or malformed value, `403` for a host that is
  not allowed. Each logs one warning.

**Pinning:** before `terraform apply`, `scripts/deploy.sh` reads the `function_url` output. If it has
the form `https://<host>/`, the script exports `TF_VAR_allowed_hosts=<host>` and prints the host. If
there is no such output (first apply), it changes nothing and the default `*` applies. An
`allowed_hosts` set by the user wins: the script keeps a `TF_VAR_allowed_hosts` that is already set,
and Terraform ranks `terraform.tfvars` and `-var` above it. `deploy.yml` runs this script after
`terraform init`, so it needs no change and no new GitHub variable.

rmcp's own check stays on. It also covers the `Origin` rules, and turning it off gains nothing.

Decided with the owner: validation plus the existing allowlist, and pinning in the next GitHub
Actions deploy.

Rejected:

- Validation only: a pinned `allowed_hosts` would still not protect the OAuth metadata.
- `PUBLIC_BASE_URL`: one more server and Terraform variable, and it needs the same second apply as
  pinning `allowed_hosts`.
- The host as a GitHub environment variable or a literal in `deploy.yml`: a manual copy of a value the
  state already holds, and it goes stale if the URL is recreated.
- Pinning in a `deploy.yml` step: the next `scripts/deploy.sh` from a workstation would write `*` again.
- Escaping the value in the shell command: the signed link still goes to the wrong host, and the
  other three callers stay open.
- A check on every route: the Lambda Web Adapter calls `/healthz` with a local host, so a pinned
  allowlist would stop the function from becoming ready.

## Impact

| Component | Impact | Files |
|---|---|---|
| Base URL | `BaseUrl` parsing, allowlist match, middleware | `src/http.rs` |
| Router | Mounts the middleware; `bundle_command` reads the extension | `src/lib.rs` |
| Auth, OAuth metadata | Read the validated `BaseUrl` | `src/auth.rs`, `src/oauth.rs` |
| OAuth metadata contract | **Breaking:** a host outside `MCP_ALLOWED_HOSTS` gets `403`, was `200`. This includes the loopback default, for example a local server behind a tunnel | `src/oauth.rs` |
| `/mcp` contract | **Breaking:** a bad or missing host, or a bad scheme, is refused before authentication. Without a token that was `401`. A scheme other than `http` and `https`, including a list such as `https,http`, gets `400` | `src/lib.rs` |
| Deploy | Reads the Function URL host from the state and pins it. The server then refuses every other host on `/mcp` and the OAuth metadata | `scripts/deploy.sh` |
| Tests | New unit and integration tests; Entra tests that send `Host: example.test` need it in their allowlist | `src/http.rs`, `tests/http.rs`, `tests/bundle.rs`, new `tests/deploy.rs` |
| Docs | `MCP_ALLOWED_HOSTS` scope, `<base>` rules, R3 | `docs/ARCHITECTURE.md` (§ 3.3, § 6.1, § 8), `docs/documents/operations/configuration.md`, `maintenance.md`, `entra-id.md`, `deploy.md`, `deploy-from-github-actions.md`, `site/get-started.html` |

No change to public Rust signatures, env vars, the deploy role or dependencies. In Terraform only the
description of `allowed_hosts` changes. The ADRs stay as they are: this change makes the ADR 0001 mitigation true.

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| A plain `terraform apply` from a workstation, as the secret rotation docs show, writes `*` again until the next deploy | Med | Low | Document: set `allowed_hosts` in `terraform.tfvars`, or redeploy |
| If the Function URL is recreated, its host changes and `/mcp` answers `403` | Low | High | Documented: run `scripts/deploy.sh` again, which pins the new host |
| A client that reaches the function under another host stops working | Low | High | None known; set `allowed_hosts` to a list if one appears |
| Between the first apply and the next deploy, a forged but well-formed host still gets the signed link | Low | Med | Documented in R3 |
| A self-hosted server behind a proxy that sends a list in `X-Forwarded-Proto` stops working | Low | Med | `400` with a logged warning; documented. Such a list already gives a broken URL today |
| The allowlist match differs from rmcp's after an rmcp upgrade | Low | Low | Both checks run on `/mcp`, so the stricter one wins |

## Acceptance criteria

### AC-1: Shell syntax never reaches the download command
**Given** `AllowedHosts::Any` and a valid token
**When** `bundle://scripted` is read with `Host: a$(id).test`, and again with `X-Forwarded-Proto: $(id)https`
**Then** both answers are `400` and neither body contains `curl`

### AC-2: A valid host and scheme still work
**Given** `AllowedHosts::Any` and a valid token
**When** `bundle://scripted` is read with `Host: example.test` and `X-Forwarded-Proto: https`
**Then** the command contains `"https://example.test/bundle/scripted?exp=`

### AC-3: Host syntax
**Given** `AllowedHosts::Any`
**When** a host is parsed
**Then** `example.test`, `my_host:8080`, `127.0.0.1:80` and `[::1]:8080` are accepted, and an empty
value, `a b`, `a"b`, `` a`id` ``, `a$(id)`, `a;b`, `a/b`, `user@a`, `a:`, `a:99999`, `a:1:2`, `[::1`,
`[x]` and non-ASCII bytes are malformed

### AC-4: Scheme syntax
**Given** a valid host
**When** the scheme is parsed
**Then** `http` and `https` are accepted, a missing header gives `http`, and an empty value, `ftp`,
`https,http` and `x"y` are malformed

### AC-5: Allowlist match
**Given** the list `a.example, b.example:443`
**When** a host is checked
**Then** `a.example`, `A.EXAMPLE`, `a.example:8080` and `b.example:443` are allowed, and `b.example`,
`b.example:80`, `c.example` and `x.a.example` are not. With `Loopback`, `localhost:8080`,
`127.0.0.1` and `[::1]:8080` are allowed and `example.test` is not

### AC-6: The OAuth metadata respects the allowlist
**Given** Entra configured and the list `example.test`
**When** each of the three metadata paths is requested with `Host: evil.test`, `Host: a$(id).test`
and `Host: example.test`
**Then** the answers are `403`, `400` and `200`, and only the last one contains a URL of this server

### AC-7: The challenge carries only a validated URL
**Given** Entra configured and the list `example.test`
**When** `POST /mcp` without a token has `Host: evil.test`, then `X-Forwarded-Proto: x"y`, then valid values
**Then** the answers are `403`, `400` and `401`, and only the `401` has a `WWW-Authenticate` header

### AC-8: Routes that build no URL accept any host
**Given** the list `example.test`
**When** `/healthz`, `/version` and a validly signed `/bundle/scripted` are requested with a loopback host
**Then** each answers `200`

### AC-9: A deploy pins the Function URL host
**Given** a stub `terraform` whose `function_url` output is `https://abc.lambda-url.eu-west-1.on.aws/`
**When** `scripts/deploy.sh --no-skills -input=false` runs
**Then** `terraform apply` receives `TF_VAR_allowed_hosts=abc.lambda-url.eu-west-1.on.aws` and the
argument `-input=false`

### AC-10: The first apply still works
**Given** a stub `terraform` whose `function_url` output is empty with exit code 0, then one that
fails with exit code 1
**When** `scripts/deploy.sh` runs
**Then** `terraform apply` runs both times without `TF_VAR_allowed_hosts`

### AC-11: An explicit value wins
**Given** the stub of AC-9 and `TF_VAR_allowed_hosts=a.example,b.example` in the environment
**When** `scripts/deploy.sh` runs
**Then** `terraform apply` receives `a.example,b.example`

### AC-12: The deployed function is pinned (manual check after the merge)
**Given** the GitHub Actions deploy of this change has finished
**When** `POST /mcp` without a token goes to the Function URL, and the function configuration is read
**Then** the answer is `401`, not `403`, and `MCP_ALLOWED_HOSTS` is the Function URL host

## Tasks

- [x] T1 — In `src/http.rs`, add `BaseUrl`, its parser with a two-variant error (malformed, not
  allowed) and the allowlist match, with failing unit tests first. — AC-3, AC-4, AC-5
- [x] T2 — Write the failing integration tests in `tests/bundle.rs` and `tests/http.rs`, and let the
  Entra test server allow `example.test`. — AC-1, AC-2, AC-6, AC-7, AC-8
- [x] T3 — Add the middleware, mount it on `/mcp` and the metadata paths, move the four callers to
  the extension and delete `base_url()` (depends on T1, T2). — AC-1, AC-2, AC-6, AC-7, AC-8
- [x] T4 — Write `tests/deploy.rs`: run a copy of `scripts/deploy.sh` with stub `build.sh`,
  `terraform` and `curl`. Then add the pinning to the script. — AC-9, AC-10, AC-11
- [x] T5 — Update the docs listed under Impact (depends on T3, T4).
- [x] T6 — Run `scripts/check-full.sh`, then move this plan to `backlog/done/` in the pull request
  (depends on T5). The pull request closes #56 and #12.
- [ ] T7 — After the merge and the approved deploy, do the manual check. — AC-12

## Out of scope

- A custom domain or a `PUBLIC_BASE_URL` setting.
- Rate limits on the open OAuth routes ([#58](https://github.com/tmnd1991/serverless-skills/issues/58)).
- `/oauth/authorize` and `/oauth/token`: they do not use the base URL.
