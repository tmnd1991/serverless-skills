# skills-server

An MCP server in Rust ([rmcp](https://github.com/modelcontextprotocol/rust-sdk)) that serves the
local `skills/` folder as **Agent Skills** (SEP-2640), deployed to **AWS Lambda** with Terraform.

- Each `skills/<name>/SKILL.md` folder is one skill. Every file in the folder is served as a
  `skill://<name>/<path>` resource.
- MCP protocol `2026-07-28` is stateless (no `initialize`, no sessions), so each Lambda
  invocation stands alone.
- The server is a plain axum app. On Lambda it runs behind the
  [AWS Lambda Web Adapter](https://github.com/awslabs/aws-lambda-web-adapter) (LWA) and is
  exposed through a Function URL. A bearer token protects it.

```
Client ──HTTPS──▶ Function URL (auth NONE, BUFFERED)
                    └─▶ LWA extension ──▶ bootstrap (axum on :8080)
                                            ├─ GET  /healthz   open
                                            └─ POST /mcp       Bearer token → rmcp StreamableHttpService (JSON)
```

## Layout

| Path | What |
|---|---|
| `src/lib.rs` | `SkillServer` (MCP handler), `build_router` (routes and bearer middleware) |
| `src/main.rs` | Reads env vars, loads the catalog once, serves on `0.0.0.0:$PORT` |
| `tests/http.rs` | Integration test: random port, checks auth, `skills/list` and `resources/read` |
| `skills/` | Skills to serve (sample: `hello`) |
| `scripts/build.sh` | `cargo lambda build --release --arm64` → `dist/` (`bootstrap` and `skills/`) |
| `terraform/` | Lambda, IAM role, Function URL with its permissions, log group, token |

## Configuration (env vars)

| Var | Default | Meaning |
|---|---|---|
| `MCP_BEARER_TOKEN` | **required** | Token that `/mcp` requires (`Authorization: Bearer …`). The server refuses to start without it. |
| `SKILLS_DIR` | `./skills` | Skills root. It is `/var/task/skills` on Lambda. |
| `PORT` | `8080` | Listen port. |
| `MCP_ALLOWED_HOSTS` | loopback | `Host` header allowlist used by rmcp against DNS rebinding. Unset means `localhost`/`127.0.0.1`/`::1`, `*` means any host, or give a comma-separated list. |
| `RUST_LOG` | `info,rmcp=warn` | Log filter. Logs are JSON on stdout. |

## Local development

```bash
cargo build && cargo test
cargo clippy --all-targets -- -D warnings && cargo fmt --check

export TOKEN=dev-token
MCP_BEARER_TOKEN=$TOKEN cargo run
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

curl -i localhost:8080/healthz                       # 200, no token needed
TOKEN=wrong call skills/list -o /dev/null -w '%{http_code}\n'   # 401
```

Requests at protocol `2026-07-28` need the `MCP-Protocol-Version`, `Mcp-Method` and
(for `resources/read`) `Mcp-Name` headers. They also need `_meta` with the protocol version,
the client capabilities and the client info. Without these the server answers `-32020`.

## Build for Lambda

Prerequisites: [Nix](https://nixos.org/download/). `build.sh` runs inside `nix-shell` (`shell.nix`:
pinned nixpkgs with cargo-lambda, Zig and rustup; `rust-toolchain.toml` adds the arm64 target).

```bash
./scripts/build.sh      # → dist/bootstrap (arm64) and dist/skills/
```

## Deploy

1. Look up the current **arm64 LWA layer version** in the
   [LWA README](https://github.com/awslabs/aws-lambda-web-adapter#readme). The ARN looks like
   `arn:aws:lambda:<region>:753240598075:layer:LambdaAdapterLayerArm64:<version>`. The version
   was `30` as of November 2026.
2. Configure and apply:

```bash
cd terraform
cp terraform.tfvars.example terraform.tfvars   # set region and lwa_layer_version
terraform init
terraform plan
terraform apply
```

Terraform zips `dist/` with `archive_file`. `source_code_hash` makes any change to the binary
or the skills redeploy the function.

What gets created:
- the Lambda function: `provided.al2023`, arm64, 256 MB, 10 s, with the LWA layer
- an IAM role with only `AWSLambdaBasicExecutionRole`
- a log group with 14-day retention
- a Function URL (`NONE`, `BUFFERED`) and the two resource-policy statements that a public
  Function URL needs (`lambda:InvokeFunctionUrl` and `lambda:InvokeFunction` via the URL).
  Terraform does not add these automatically the way the console does. Without them every
  request gets a 403.
- a random 48-character bearer token, passed to the function as `MCP_BEARER_TOKEN`

### Test the deployment

```bash
cd terraform
export URL=$(terraform output -raw mcp_endpoint)
export TOKEN=$(terraform output -raw bearer_token)
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform output -raw function_url)healthz"
```

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.

### Host allowlist

rmcp checks the `Host` header, and by default it accepts only loopback hosts. The Function URL
hostname exists only after the function is created, so referencing it from the function's own
env would be a dependency cycle. For that reason `allowed_hosts` defaults to `*`, and the bearer
token is the access control. To pin it after the first apply:

```bash
terraform apply -var "allowed_hosts=$(terraform output -raw function_url | sed -E 's#https://([^/]+)/#\1#')"
```

### Rotate the token

```bash
terraform apply -replace=random_password.bearer
```

### State

State is local (`terraform/terraform.tfstate`) and contains the token. To share it, use the
commented-out S3 backend in `terraform/versions.tf`. Commit `.terraform.lock.hcl` after your
first `terraform init`.

## Add a skill

1. Create `skills/<name>/SKILL.md` with frontmatter:
   ```markdown
   ---
   name: <name>            # must equal the folder name, otherwise the skill is rejected
   description: What it does and when to use it.   # 1–1024 characters
   ---
   ```
2. Add any supporting files in the same folder. Each one is served as `skill://<name>/<file>`.
3. Check it locally (`cargo run`, then `call skills/list`), then run `./scripts/build.sh` and
   `terraform apply`.

Skills are loaded once at cold start. There is no hot reload, so a redeploy is how you change
them.
