# Materialize skill files locally through a signed bundle URL

ADR: [ADR-0002](../docs/documents/architecture/adr/0002-skill-files-via-signed-bundle-url.md)

## Goal

Make skills that ship scripts and other files usable from Claude Code. When the server serves
`SKILL.md`, it appends a block with a short-lived signed URL and one command. The agent runs the
command, and the skill's files land in `.tmp-skills/skills/<name>/`. The user logs in once.

## Current state

- `src/lib.rs`: `SkillServer::read_resource` returns the catalog content unchanged. The request
  `Parts` are in `ctx.extensions`; `visible()` already reads them for `?skills=`.
- `src/lib.rs`: `AppConfig { auth, allowed_hosts }`; `build_router` mounts `/healthz`,
  `/version`, `/mcp` (behind `auth::require_auth`) and the Entra routes from `src/oauth.rs`.
- `src/oauth.rs`: private `base_url(headers)` builds `<proto>://<host>` from
  `X-Forwarded-Proto` and `Host`.
- `src/source.rs`: unpacks `tar.gz` with `flate2` and `tar`. No code writes archives.
- `Cargo.toml`: `subtle`, `flate2`, `tar` present. `sha2` is in `Cargo.lock` only, as a
  transitive dependency.
- Terraform: `random_password.bearer` sets `MCP_BEARER_TOKEN`.
- No skill in `skills/` has files that need to be run.

## Decisions (agreed with the user, 2026-12-07)

| Question | Decision |
|---|---|
| Single login | Signed URL issued from inside the authenticated MCP call. No second login. |
| Target client | Claude Code only, bash, including Windows 11 (Git Bash). Copilot out of scope. |
| Where instructions go | Appended to `SKILL.md` on `resources/read`, only for skills with more files. |
| Extract location | `.tmp-skills/skills/<name>/` in the project. |
| `.gitignore` | The block tells the agent to add `.tmp-skills/` if missing. |
| Archive | `tar.gz`, entries under `skills/<name>/`. |
| TTL | `BUNDLE_URL_TTL_SECS`, default `300`. |
| Signed fields | Skill name and `exp`, not the content hash (ADR-0002 Alternative 7). |

## Approach

**Configuration**

| Env var | Terraform | Meaning |
|---|---|---|
| `BUNDLE_SIGNING_KEY` | `random_password.bundle_key` (48 chars), always set | HMAC-SHA256 key. Unset: no `/bundle` route, no injected block. |
| `BUNDLE_URL_TTL_SECS` | variable `bundle_url_ttl_secs`, default `300` | Lifetime of a signed URL. Must be `> 0`. |

A key shorter than 32 bytes fails startup.

**Signing** (new module `src/bundle.rs`):
- `sig = lowercase hex(HMAC-SHA256(key, "<name>\n<exp>"))`, `exp` in Unix seconds.
- Check: recompute, compare with `subtle` in constant time, then `now <= exp`.
- The key type redacts itself in `Debug`, like `BearerToken`.

**Route** `GET /bundle/{name}?exp=<u64>&sig=<hex>`, open, outside `require_auth` and the
refresher:
- Missing or malformed `exp`/`sig`, bad signature, expired: `403`, empty body.
- Valid signature, unknown skill: `404`.
- Otherwise `200`, `Content-Type: application/gzip`, `Cache-Control: no-store`, body = archive.
- Logs `skill bundle served` with the skill name. Never logs `sig`.

**Archive**: built per request from the current catalog, the same one the MCP handler serves.
Entries `skills/<name>/<path>`, regular files and directories only.

**Injected block**: appended to the text of `skill://<name>/SKILL.md` when the skill has at least
one other file and a key is set. `<base>` comes from `base_url` (moved to a shared place):

````markdown

---

## Skill files

This skill has files next to `SKILL.md`. Before you use them, run this command from the project root:

```bash
curl -fsSL --create-dirs -o .tmp-skills/<name>.tgz "<base>/bundle/<name>?exp=<exp>&sig=<sig>" && tar -xzf .tmp-skills/<name>.tgz -C .tmp-skills
```

Resolve every relative path in this skill against `.tmp-skills/skills/<name>/`.
If `.gitignore` does not list `.tmp-skills/`, add it.
The link expires at <exp as RFC 3339 UTC>. If the command fails with `403`, read `SKILL.md` again for a new link.
````

**Dependencies**: `hmac` and `sha2` (direct). `hex` only if `sha2`/`hmac` give no hex encoding;
otherwise format by hand.

## Impact

| Component | Impact | Files |
|---|---|---|
| Signing and archive | New module | `src/bundle.rs` (new) |
| MCP handler | `read_resource` appends the block to `SKILL.md` | `src/lib.rs` |
| `AppConfig` (public lib API) | New field `bundle: Option<BundleConfig>`. **Breaking for library users** that build it with a struct literal (only `main.rs` and `tests/` today). | `src/lib.rs` |
| HTTP contract | New open route `GET /bundle/{name}`. `resources/read` of `SKILL.md` returns changed text. | `src/lib.rs`, `src/bundle.rs` |
| `base_url` | Moved out of `src/oauth.rs` so both modules use it | `src/oauth.rs`, new shared location |
| Env config | Two new vars | `src/main.rs` |
| Terraform | New key, new variable, two env vars | `terraform/main.tf`, `terraform/variables.tf`, `terraform/terraform.tfvars.example` |
| Dependencies | `hmac`, `sha2`; cargo-deny check | `Cargo.toml`, `deny.toml` if needed |
| Docs | README (config, flow, Claude Code allow rule); ARCHITECTURE (§2, §3, D4, new risk, limitations); ADR-0002 to `accepted` | `README.md`, `docs/ARCHITECTURE.md`, ADR |
| Sample skill | A sample skill with a script, to test and demo | `skills/` |
| Tests | Unit tests in `src/bundle.rs`; integration tests in `tests/http.rs` | |

## Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Leaked URL works until `exp` | Med | Low | 300 s TTL, one skill, read-only. Key rotation revokes all. |
| Compromised skills source injects scripts the agent runs | Low | High | Private versioned bucket; Claude Code asks before running scripts unless allowed. |
| The rmcp catalog does not expose file bytes or Unix modes | Med | Med | Check in T2 first. Fallback: read files from the catalog root on disk. |
| Scripts lose the executable bit | High | Low | See open question 2. |
| Claude Code allow rules do not match the `&&` command | Med | Low | Verify in T10; change the command shape or the documented rules. |
| `Host` forged by the caller | Low | Low | Affects only that caller's response. Pin `allowed_hosts` (R3). |

## Acceptance criteria

### AC-1: Valid URL downloads the skill
**Given** a key and a skill `scripted` with `SKILL.md` and `scripts/run.sh`
**When** a client calls `GET /bundle/scripted` with a URL signed now
**Then** the response is `200` `application/gzip`, and the archive holds `skills/scripted/SKILL.md` and `skills/scripted/scripts/run.sh` with the stored bytes

### AC-2: Expired URL is refused
**Given** a URL with `exp` one second in the past and a valid signature
**When** a client calls it
**Then** the response is `403`

### AC-3: Tampered URL is refused
**Given** a valid URL
**When** the client changes the skill name, `exp` or one character of `sig`, or drops `sig`
**Then** each response is `403`

### AC-4: Unknown skill
**Given** a validly signed URL for a skill that is not in the catalog
**When** a client calls it
**Then** the response is `404`

### AC-5: Block is appended for skills with files
**Given** a key and `Host: example.test`, `X-Forwarded-Proto: https`
**When** a client reads `skill://scripted/SKILL.md`
**Then** the text is the stored file followed by the block, with a URL starting `https://example.test/bundle/scripted?exp=` that passes AC-1

### AC-6: No block for single-file skills
**Given** a key and a test skill with only `SKILL.md` (`hello` also has `examples.md`, so it does not qualify)
**When** a client reads its `SKILL.md`
**Then** the text equals the stored file

### AC-7: No key, no feature
**Given** `BUNDLE_SIGNING_KEY` unset
**When** a client reads `skill://scripted/SKILL.md` and calls `GET /bundle/scripted`
**Then** the text equals the stored file and the route answers `404`

### AC-8: Other resources are unchanged
**Given** a key
**When** a client reads `skill://scripted/scripts/run.sh`
**Then** the content equals the stored file

### AC-9: Config validation
**Given** `BUNDLE_URL_TTL_SECS=0`, or a non-integer, or a key shorter than 32 bytes
**When** `main.rs` builds the config
**Then** it fails with an error naming the variable

### AC-10: The route needs no bearer token and triggers no refresh
**Given** S3 mode with a refresher
**When** a client calls a valid `/bundle` URL without `Authorization`
**Then** the response is `200` and the refresher is not triggered

### AC-11: End to end in Claude Code (manual)
**Given** the deployed function, `.mcp.json` and the allow rules from README
**When** a user asks Claude Code, on Linux and on Windows 11, to use the sample skill
**Then** the agent runs the command without an extra prompt, the files are in `.tmp-skills/skills/<name>/`, `.tmp-skills/` is in `.gitignore`, and the skill's script runs

## Tasks

- [ ] T1 — `src/bundle.rs`: key type, sign and verify with an injected clock. Unit tests. — AC-2, AC-3
- [ ] T2 — Check what the rmcp catalog exposes (bytes, modes). Archive builder from the catalog. Unit test round trip. (depends on T1) — AC-1
- [ ] T3 — `BundleConfig` in `AppConfig`; mount `GET /bundle/{name}` only with a key, outside auth and refresh. (depends on T2) — AC-1 to AC-4, AC-7, AC-10
- [ ] T4 — Share `base_url`; append the block in `read_resource`. (depends on T3) — AC-5 to AC-8
- [ ] T5 — `main.rs`: parse `BUNDLE_SIGNING_KEY` and `BUNDLE_URL_TTL_SECS`. Unit tests. (depends on T3) — AC-9
- [ ] T6 — Integration tests in `tests/http.rs`: read `SKILL.md`, take the URL from the block, download, unpack, compare. (depends on T4) — AC-1 to AC-8, AC-10
- [ ] T7 — Sample skill with a script in `skills/`. (depends on open question 3)
- [ ] T8 — Terraform: `random_password.bundle_key`, `bundle_url_ttl_secs`, env vars; tfvars example. (depends on T5)
- [ ] T9 — Docs: README, ARCHITECTURE, ADR-0002 to `accepted`. (depends on T1–T8)
- [ ] T10 — Deploy and verify AC-11 manually; record a fact with the Claude Code version. (depends on T8)

`./scripts/check-full.sh` passes after each task.

## Open questions

1. **No key.** The plan keeps ADR-0002: with `BUNDLE_SIGNING_KEY` unset, the feature is off. Should
   the server instead refuse to start without it?
2. **Executable bit.** If the catalog has no Unix modes, every file arrives as `0644`. Options:
   (a) the block tells the agent to run scripts through their interpreter (`bash scripts/run.sh`);
   (b) the archive marks files under `scripts/` as `0755`; (c) keep modes from disk, if available.
3. **Sample skill.** Add a new demo skill with a script to `skills/`, or keep `skills/` unchanged
   and use a test fixture only?

## Out of scope

- GitHub Copilot and PowerShell.
- Deleting stale files from earlier extractions.
- Content-hash pinning or signing of skill files.
- Revoking a single URL before `exp`.
- Presigned S3 URLs.
