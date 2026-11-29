# skills-server

An MCP server in Rust ([rmcp](https://github.com/modelcontextprotocol/rust-sdk)) that serves a
folder of **Agent Skills** (SEP-2640), deployed to **AWS Lambda** with Terraform. The skills
are either bundled in the Lambda zip (default) or fetched from S3 and refreshed without a
redeploy (see [Skills from S3](#skills-from-s3)).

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
                                            ├─ GET  /version   open (git SHA of the build)
                                            └─ POST /mcp       Bearer token → rmcp StreamableHttpService (JSON)
```

## Layout

| Path | What |
|---|---|
| `src/lib.rs` | `SkillServer` (MCP handler), `Refresher` (S3 refresh), `build_router` (routes and middleware) |
| `src/filter.rs` | `SkillFilter`: the `?skills=` filter that narrows which skills a request sees |
| `src/auth.rs` | `BearerToken` (redacted in logs) and the `require_bearer` middleware on `/mcp` |
| `src/source.rs` | `S3Source`: downloads `skills.tar.gz` and unpacks it safely under `/tmp` |
| `src/main.rs` | Reads env vars, loads the catalog once, serves on `0.0.0.0:$PORT` |
| `tests/http.rs` | Integration test: random port, checks auth, `skills/list` and `resources/read` |
| `skills/` | Skills to serve (sample: `hello`) |
| `scripts/build.sh` | `cargo lambda build --release --arm64` → `dist/` (`bootstrap`, and `skills/` unless `--no-skills`) |
| `scripts/deploy.sh` | `build.sh` + `terraform apply` (never uploads skills), then prints `/version` |
| `terraform/` | Lambda, IAM role, Function URL with its permissions, log group, token, optional skills bucket |

## Configuration (env vars)

| Var | Default | Meaning |
|---|---|---|
| `MCP_BEARER_TOKEN` | **required** | Token that `/mcp` requires (`Authorization: Bearer …`). The server refuses to start without it. |
| `SKILLS_DIR` | `./skills` | Bundled mode: skills root. It is `/var/task/skills` on Lambda. |
| `SKILLS_S3_URI` | unset | `s3://bucket/key` of a skills `.tar.gz`. When set, it replaces `SKILLS_DIR` (S3 mode). |
| `SKILLS_REFRESH_SECS` | `60` | S3 mode: minimum seconds between update checks. `0` means cold start only. |
| `SKILLS_REFRESH_WAIT_MS` | `300` | S3 mode: how long a request waits for a running update before it is served with the current skills. |
| `SKILLS_FETCH_TIMEOUT_SECS` | `5` | S3 mode: S3 connect/read timeout. A whole refresh is capped at twice this. |
| `PORT` | `8080` | Listen port. |
| `MCP_ALLOWED_HOSTS` | loopback | `Host` header allowlist used by rmcp against DNS rebinding. Unset means `localhost`/`127.0.0.1`/`::1`, `*` means any host, or give a comma-separated list. |
| `RUST_LOG` | `info,rmcp=warn` | Log filter. Logs are JSON on stdout. |

## Local development

Prerequisites: [Nix](https://nixos.org/download/). Enter the pinned toolchain with `nix-shell`, or run
`direnv allow` once so `.envrc` loads it on `cd`. Outside nix, macOS fails to link the tests (`-liconv`).

```bash
nix-shell                        # skip with direnv
./scripts/check.sh               # fmt, clippy, tests
./scripts/check-full.sh          # + cargo machete, cargo deny, terraform checks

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
./scripts/build.sh               # → dist/bootstrap (arm64) and dist/skills/
./scripts/build.sh --no-skills   # → dist/bootstrap only (S3 mode)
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

Afterwards, `./scripts/deploy.sh` builds and applies in one step: add `--no-skills` in S3 mode,
and put any `terraform apply` arguments after it. It never uploads skills to S3.

Terraform zips `dist/` with `archive_file`. `source_code_hash` makes any change to the binary
or the bundled skills redeploy the function.

What gets created:
- the Lambda function: `provided.al2023`, arm64, 256 MB, 10 s, with the LWA layer
- an IAM role with only `AWSLambdaBasicExecutionRole`
- a log group with 14-day retention
- a Function URL (`NONE`, `BUFFERED`) and the two resource-policy statements that a public
  Function URL needs (`lambda:InvokeFunctionUrl` and `lambda:InvokeFunction` via the URL).
  Terraform does not add these automatically the way the console does. Without them every
  request gets a 403.
- a random 48-character bearer token, passed to the function as `MCP_BEARER_TOKEN`

### Skills from S3

To change skills without redeploying, apply with `skills_source = "s3"`. Terraform then creates
a private bucket with versioning, grants the function `s3:GetObject` on the tarball, and sets
`SKILLS_S3_URI`. Publish the skills after the first apply. Until you do, cold starts fail
because there is nothing to fetch.

```bash
./scripts/build.sh --no-skills
terraform -chdir=terraform apply -var skills_source=s3
tar -czf - -C skills . | aws s3 cp - "$(terraform -chdir=terraform output -raw skills_s3_uri)"
```

How updates reach the function:
- **Cold start:** the function downloads the tarball and unpacks it to `/tmp/skills`. The
  catalog is held in memory.
- **Warm:** there is no timer, because Lambda freezes between invocations, and an idle function
  makes no S3 calls. On an authenticated `/mcp` request, if `SKILLS_REFRESH_SECS` have passed
  since the last check, the function starts a background task. The task does a conditional
  `GetObject` (`If-None-Match`, so an unchanged tarball costs one `304`). If the tarball
  changed, the task unpacks it and swaps the catalog in.
- **Bounded wait:** the request waits up to `SKILLS_REFRESH_WAIT_MS` for the task. If the task
  finishes in time, this request already sees the new skills. If not, the request is served
  with the old skills, the task keeps running, and the next requests wait on that same task
  instead of starting another.
- **Failures:** S3 errors, timeouts and bad archives are logged, and the old skills keep
  serving. The next check is one interval later.
- **Unpacking:** only regular files and directories are extracted. Symlinks, hardlinks and paths
  that escape the root are skipped.
- **Rollback:** restore a previous version of the object in S3. The bucket keeps versions.

To publish from a separate skills repo, run the same upload in CI. For example, in GitHub
Actions, with credentials allowed to `s3:PutObject`:

```yaml
- run: tar -czf - -C skills . | aws s3 cp - "$SKILLS_S3_URI"
```

### Test the deployment

```bash
cd terraform
export URL=$(terraform output -raw mcp_endpoint)
export TOKEN=$(terraform output -raw bearer_token)
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform output -raw function_url)healthz"
curl "$(terraform output -raw function_url)version"   # git SHA the binary was built from
```

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.

### Filtering skills per client

Add `?skills=` to the endpoint URL to limit what a client sees: comma-separated globs matched
against skill names, with `!` to exclude, e.g. `$URL?skills=git-*,aws-*,!aws-legacy`. Skills that
don't match are left out of `skills/list` and `resources/list`, and reading them answers as if
they didn't exist. An invalid pattern returns `-32602`. This is a convenience, not access
control: anyone with the token can drop the parameter.

### Use it from a project (`.mcp.json`)

To connect Claude Code (or any client that reads `.mcp.json`) to the server, put this file at
the root of the project. Replace the URL with `terraform output -raw mcp_endpoint`, and change
or remove `?skills=` to choose which skills the project sees:

```json
{
  "mcpServers": {
    "skills": {
      "type": "http",
      "url": "https://<url-id>.lambda-url.<region>.on.aws/mcp?skills=git-*,aws-*,!aws-legacy",
      "headers": {
        "Authorization": "Bearer ${SKILLS_MCP_TOKEN}"
      }
    }
  }
}
```

`${SKILLS_MCP_TOKEN}` is expanded from the environment when the client starts, so the file can
be committed without the token. Each user sets it once:

```bash
export SKILLS_MCP_TOKEN=$(terraform -chdir=terraform output -raw bearer_token)
```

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
3. Check it locally (`cargo run`, then `call skills/list`). Then:
   - **bundled:** `./scripts/build.sh` and `terraform apply`. Bundled skills load once per cold
     start.
   - **S3:** upload the tarball (see [Skills from S3](#skills-from-s3)). Warm functions pick it up within
     `SKILLS_REFRESH_SECS`.
