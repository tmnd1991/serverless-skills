# ADR-0002: Materialize skill files locally through a signed bundle URL

**Date**: 2026-12-07
**Status**: accepted
**Deciders**: Antonio Murgia

Plan: [backlog/done/2026-12-07-skill-bundles.md](../../../../backlog/done/2026-12-07-skill-bundles.md)

## Context

A skill can hold scripts, templates and other files next to `SKILL.md`. Its instructions refer to
them by relative path, for example `scripts/check.sh`. The server serves each file as a
`skill://<name>/<path>` resource, but no MCP client writes resources to disk. The agent cannot
run a script that exists only as a resource, so these skills do not work.

Constraints from the user:

- Users log in once. The MCP client holds the token, and no client exposes it to the shell. A
  download that needs its own login is a second login.
- Target client: Claude Code, including on Windows 11 (its Bash tool runs Git Bash there).
  GitHub Copilot is out of scope for now.
- Skill files are a few KB.
- The agent does the whole setup. The user grants at most one permission rule.
- Files go to `.tmp-skills/skills/<name>/` in the project.

## Decision

The server appends a fixed pointer to `SKILL.md`. The pointer names the resource
`bundle://<name>`, which holds a short-lived signed download command. The agent reads it and
runs it. The pointer is fixed because clients such as Claude Code check the size and digest of
`SKILL.md` against `skills/get`; a per-read signed URL inside it makes the skill fail to load.

```mermaid
sequenceDiagram
    participant A as Claude Code agent
    participant S as skills-server
    A->>S: POST /mcp resources/read skill://<name>/SKILL.md (Bearer token)
    S-->>A: SKILL.md + fixed pointer
    A->>S: POST /mcp resources/read bundle://<name> (Bearer token)
    S-->>A: command with signed URL
    A->>S: GET /bundle/<name>?exp=<unix>&sig=<hmac> (no token)
    S-->>A: tar.gz with skills/<name>/...
    Note over A: files in .tmp-skills/skills/<name>/
```

- **Signed URL.** `sig` is HMAC-SHA256 over the skill name and `exp`, with the key
  `BUNDLE_SIGNING_KEY`. `exp` is the issue time plus `BUNDLE_URL_TTL_SECS` (default `300`).
  The 300 s leave time for the user to answer the permission prompt. An expired URL answers
  `403`, and the agent reads `bundle://<name>` again for a fresh one. Terraform generates the key, like the static bearer token. The server is stateless: any instance
  with the key can check any URL.
- **Route.** `GET /bundle/<name>` is open: the signature replaces the bearer token. It checks the
  signature in constant time, then `exp`. It answers `403` for a bad or expired signature and
  `404` for an unknown skill. It ignores `?skills=`: the server signs only URLs for skills the
  request could see. `?skills=` hides `bundle://<name>` of filtered skills.
- **Archive.** `tar.gz` of the skill folder, entries under `skills/<name>/`, regular files only.
  The catalog decides which skill and which files exist. Bytes and permission bits (`rwx`, no
  setuid) come from the files under the catalog root. The server forces no mode and adds no
  instruction about modes.
- **Injected block.** `resources/read` of `skill://<name>/SKILL.md` returns the stored file plus a
  fixed block, only when the skill has files other than `SKILL.md`. `skills/get`,
  `resources/list` and directory reads report the size and digest of that text. The block tells
  the agent to:
  1. read `bundle://<name>` and run the command in it;
  2. resolve the skill's relative paths against `.tmp-skills/skills/<name>/`;
  3. add `.tmp-skills/` to the project `.gitignore` if it is not there.
- **Command.** `curl` and `tar` exist on Linux, macOS and Windows 11. `--create-dirs` replaces a
  `mkdir -p`. No pipe, so binary data cannot be corrupted:

  ```bash
  curl -fsSL --create-dirs -o .tmp-skills/<name>.tgz "<base>/bundle/<name>?exp=...&sig=..." && tar -xzf .tmp-skills/<name>.tgz -C .tmp-skills
  ```

- **Base URL.** Built from `X-Forwarded-Proto` and `Host`, as the OAuth metadata is (ADR-0001).
- **Required key.** The server refuses to start without `BUNDLE_SIGNING_KEY` (at least 32 bytes).
  The route is always mounted.
- **Names.** Only skills whose name uses letters, digits, `-`, `.` and `_` get the block, so the
  name is safe in a URL, a path and the shell command.
- **Size** (added 2026-12-13). A Function URL response is capped at 6 MB, so a bundle over 4.5 MB
  fails. The server logs a warning when it loads such a skill. The block then advises against the
  download, and `bundle://<name>` does not exist. The skill is still served.

## Alternatives Considered

### Alternative 1: The agent reads each file with `resources/read` and writes it
- **Pros**: no server change.
- **Cons**: one round trip and one write per file; the content passes through the model twice;
  executable bits are lost; the agent can corrupt files.
- **Why not**: unreliable and token-heavy.

### Alternative 2: Bundle route protected by the bearer token
- **Pros**: no new auth mechanism.
- **Cons**: the shell has no token. Entra users would need a second login.
- **Why not**: violates the single-login constraint.

### Alternative 3: Presigned S3 URL
- **Pros**: no download traffic through Lambda.
- **Cons**: bundled mode has no bucket; needs per-skill objects or a per-skill archive in S3.
- **Why not**: does not cover the default mode. Skill files are KB, so the 6 MB Function URL
  limit is not a concern.

### Alternative 4: Companion CLI
- **Pros**: best UX, can cache and verify.
- **Cons**: a second artifact to build and release per platform; needs its own login.
- **Why not**: violates the single-login and single-permission constraints.

### Alternative 5: Run scripts on the server as MCP tools
- **Pros**: nothing reaches the client.
- **Cons**: 10 s, 256 MB, no arbitrary runtimes; scripts often need the user's project.
- **Why not**: does not fit Lambda or the use case; large security surface.

### Alternative 6: Put the signed URL inside `SKILL.md`
- **Pros**: one read, no second resource.
- **Cons**: the text and its digest change on every read. Claude Code rejects the skill: "the content of its SKILL.md file does not match the size that the server listed".
- **Why not**: tried first and failed with Claude Code. The signed command moved to a second resource (see Alternative 8).

### Alternative 7: Bind the signature to the skill content hash too
- **Pros**: the download matches the `SKILL.md` the agent read.
- **Cons**: an S3 refresh between read and download makes the URL fail; every read hashes the
  skill tree.
- **Why not**: the TTL is short, so a mismatch is rare.

### Alternative 8: Serve the command as `skill://<name>/.bundle`
- **Pros**: the command stays under the skill's own URI.
- **Cons**: with a skill loaded, Claude Code (verified in 2.1.337) reads under `skill://<name>/` only the files in the skill's `resources`. It rejects others: "This file was not used, because its address does not name a file of this skill." `.bundle` cannot be listed: the signed URL changes on each read, so it has no stable size or digest.
- **Why not**: tried and failed. The command now lives in `bundle://<name>`, with no backward compatibility.

## Consequences

### Positive
- Skills with scripts work in Claude Code after one login.
- Skill authors write plain relative paths. The server adds the setup instructions.
- One permission rule covers every skill, for example
  `Bash(curl -fsSL --create-dirs -o .tmp-skills/*)` and `Bash(tar -xzf .tmp-skills/*)`.
  <!-- TODO(owner): verify in Claude Code that these rules match the compound `&&` command (plan T10). -->

### Negative
- `resources/read` of `SKILL.md` no longer returns the stored bytes for skills with files. The
  server reports the size and digest of the changed text. The agent needs one more read for the
  command.
- New open route and a new secret. D4 in ARCHITECTURE needs an amendment.
- New dependencies `hmac` and `sha2`. `subtle`, `flate2` and `tar` are already in use.
- `AppConfig` has a new required field `bundle`. This breaks library users that build it by hand.
- Every deployment and local run needs `BUNDLE_SIGNING_KEY`.
- Re-extracting overwrites files but does not delete files removed from the skill. Stale files
  stay until the user deletes `.tmp-skills/`.

### Risks
- **The URL is a bearer credential until `exp`.** It can leak through transcripts or logs.
  Mitigation: short TTL, bound to one skill, read-only, configurable via `BUNDLE_URL_TTL_SECS`.
- **Code execution from the skills source.** Before, a compromised bucket or build injected only
  text. Now it injects scripts the agent runs. Mitigation: the bucket is private and versioned;
  Claude Code asks before running a script unless the user allows it.
- **Host header.** A client that sends a forged `Host` gets a URL to another host, but only in its
  own response. Mitigation: pin `allowed_hosts` (ARCHITECTURE R3).
- **Client behaviour.** The flow relies on the agent following the injected block. Mitigation:
  verify with Claude Code and record a fact with its version.
