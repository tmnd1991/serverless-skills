<img src="site/assets/favicon.svg" alt="serverless-skills logo: a game cartridge shaped like a skill file, plugged into a console" width="112">

# serverless-skills

[![Deploy](https://github.com/tmnd1991/serverless-skills/actions/workflows/deploy.yml/badge.svg?branch=main)](https://github.com/tmnd1991/serverless-skills/actions/workflows/deploy.yml)

An MCP server in Rust ([rmcp](https://github.com/modelcontextprotocol/rust-sdk)) that serves a
folder of **Agent Skills** (SEP-2640), deployed to **AWS Lambda** with Terraform.

- Each `skills/<name>/SKILL.md` folder is one skill. Every file in the folder is served as a
  `skill://<name>/<path>` resource.
- The skills are either bundled in the Lambda zip (default) or fetched from S3 and refreshed
  without a redeploy.
- An API Gateway JWT authorizer protects `/mcp`: users log in with Entra ID, and the server has no authentication code.

**Website: <https://tmnd1991.github.io/serverless-skills/>**. Start with
[Get started](https://tmnd1991.github.io/serverless-skills/get-started.html), then read
[Skill sets](https://tmnd1991.github.io/serverless-skills/skillsets.html).

```
Client ──HTTPS──▶ API Gateway HTTP API (JWT authorizer on /mcp)
                    └─▶ LWA extension ──▶ skills-server (axum on :8080)
                                            ├─ ANY  /mcp             Entra token, checked by the gateway
                                            ├─ GET  /bundle/{name}   signed URL
                                            ├─ /.well-known/*, /oauth/*   Entra login, open
                                            └─ GET  /healthz, /version   open
```

## Quick start

Prerequisites: [Nix](https://nixos.org/download/).

```bash
nix-shell
export BUNDLE_SIGNING_KEY=dev-signing-key-0123456789abcdefghij   # at least 32 bytes
MCP_AUTH_DISABLED=1 cargo run                                    # http://localhost:8080/mcp, no authentication
```

Next: [call the local server](docs/documents/operations/local-development.md),
[deploy it](docs/documents/operations/deploy.md) or
[add a skill](docs/documents/usage/add-a-skill.md).

## Documentation

| Where | When to read it |
|---|---|
| [Usage](docs/documents/usage/README.md) | Write skills, group them in skill sets, connect a client |
| [Operations](docs/documents/operations/README.md) | Configure, run, deploy and maintain the server |
| [Architecture](docs/ARCHITECTURE.md) | Structure, boundaries, contracts and risks |
| [Decision records](docs/documents/architecture/adr/README.md) | Why the system is shaped as it is |
| [Facts](docs/facts/README.md) | Verified behaviour of Entra ID, Lambda and MCP clients |
| [Contributing](CONTRIBUTING.md) | Before you change anything |
