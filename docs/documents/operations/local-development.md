# Local development

Prerequisites: [Nix](https://nixos.org/download/). Enter the pinned toolchain with `nix-shell`, or run
`direnv allow` once so `.envrc` loads it on `cd`. Outside nix, macOS fails to link the tests (`-liconv`).

Locally there is no gateway, so the server does no authentication at all. That is safe only on
your machine, which is why it needs `MCP_AUTH_DISABLED=1`, listens on `127.0.0.1` and refuses to start
on Lambda or with other hosts allowed:

```mermaid
flowchart LR
    subgraph local["Your machine"]
        cu["curl / MCP Inspector<br/>(no token needed)"] --> srv["cargo run<br/>MCP_AUTH_DISABLED=1<br/>127.0.0.1:8080"]
    end
    subgraph aws["AWS"]
        c["MCP client"] --> g["API Gateway + authorizer"] --> f["same server binary<br/>(started only on Lambda)"]
    end
```

```bash
nix-shell                        # skip with direnv
./scripts/check.sh               # fmt, clippy, tests
./scripts/check-full.sh          # + cargo machete, cargo deny, terraform checks

export TOKEN=dev-token
export BUNDLE_SIGNING_KEY=dev-signing-key-0123456789abcdefghij   # at least 32 bytes
MCP_AUTH_DISABLED=1 cargo run   # no authentication, loopback only
```

Then, in another shell:

```bash
call() { # $1=method  $2=extra params json (may be empty)  $3=Mcp-Name (optional)
  curl -s ${URL:-http://localhost:8080/mcp} \
    -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' \
    -H 'MCP-Protocol-Version: 2026-07-28' -H "Mcp-Method: $1" ${3:+-H "Mcp-Name: $3"} \
    -H "Authorization: Bearer $TOKEN" \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":{$2\"_meta\":{\"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\"io.modelcontextprotocol/clientCapabilities\":{},\"io.modelcontextprotocol/clientInfo\":{\"name\":\"t\",\"version\":\"1\"}}}}"
}
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md

curl -i localhost:8080/healthz                       # 200
```

Requests at protocol `2026-07-28` need the `MCP-Protocol-Version`, `Mcp-Method` and
(for `resources/read`) `Mcp-Name` headers. They also need `_meta` with the protocol version,
the client capabilities and the client info. Without these the server answers `-32020`.

## Build for Lambda

Prerequisites: [Nix](https://nixos.org/download/). `build.sh` runs inside `nix-shell` (`shell.nix`:
pinned nixpkgs with cargo-lambda, Zig and rustup; `rust-toolchain.toml` adds the arm64 target).

```bash
./scripts/build.sh               # → dist/bootstrap, dist/skills-server, dist/authorizer (arm64) and dist/skills/
./scripts/build.sh --no-skills   # → without dist/skills/ (S3 mode)
```

## Folders

The modules in `src/` and the tests are listed in
[ARCHITECTURE § 3.3](../../ARCHITECTURE.md#33-level-3--code-structure).

| Path | What |
|---|---|
| `schemas/skillset.v1.schema.json` | JSON Schema of `skillset.yaml`, the source of truth for its format |
| `tests/fixtures/skills/` | Test-only skills, with and without extra files |
| `tests/fixtures/entra/` | Test-only RSA keys (PEM and JWK) to sign and verify Entra tokens in tests |
| `skills/` | Skills to serve (sample: `hello`) |
| `lambda/bootstrap` | Lambda entry script: loads one secret, then starts the server or the authorizer. Not used in local runs |
| `scripts/build.sh` | `cargo lambda build --release --arm64` → `dist/` (`bootstrap`, `skills-server`, `authorizer`, and `skills/` unless `--no-skills`) |
| `scripts/deploy.sh` | `build.sh` + `terraform apply` with `allowed_hosts` pinned (never uploads skills), then prints `/version` |
| `terraform/` | two Lambda functions (server, authorizer) with their IAM roles and log groups, the API Gateway REST API, secrets, optional skills bucket |
| `terraform/bootstrap/` | One-time setup for CI: GitHub OIDC provider and deploy role, optional GitLab OIDC provider and skills publish role |
| `site/` | GitHub Pages website (static, no build step), published by `.github/workflows/pages.yml` |
