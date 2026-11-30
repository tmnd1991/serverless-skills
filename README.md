# skills-server

An MCP server in Rust ([rmcp](https://github.com/modelcontextprotocol/rust-sdk)) that serves a
folder of **Agent Skills** (SEP-2640), deployed with Terraform to **AWS Lambda** or **Azure
Functions**. The skills are either bundled in the deployment zip (default) or fetched from
remote storage and refreshed without a redeploy. Remote storage is S3 on AWS (see
[Skills from S3](#skills-from-s3)) or Azure Blob Storage on Azure (see
[Skills from Blob Storage](#skills-from-blob-storage)).

- Each `skills/<name>/SKILL.md` folder is one skill. Every file in the folder is served as a
  `skill://<name>/<path>` resource.
- MCP protocol `2026-07-28` is stateless (no `initialize`, no sessions), so each request stands
  alone.
- The server is a plain axum app. On Lambda it runs behind the
  [AWS Lambda Web Adapter](https://github.com/awslabs/aws-lambda-web-adapter) (LWA) and is
  exposed through a Function URL. A bearer token protects it.
- On Azure Functions it runs as a custom handler on the Flex Consumption plan. Microsoft Entra ID
  built-in authentication protects it, and the app runs with `MCP_AUTH=platform`.

```
AWS:
Client ──HTTPS──▶ Function URL (auth NONE, BUFFERED)
                    └─▶ LWA extension ──▶ bootstrap (axum on :8080)
                                            ├─ GET  /healthz   open
                                            ├─ GET  /version   open (git SHA of the build)
                                            └─ POST /mcp       Bearer token → rmcp StreamableHttpService (JSON)

Azure:
Client ──HTTPS──▶ Entra ID built-in auth (Return401; /healthz and /version excluded)
                    └─▶ Functions host (mcp-custom-handler) ──▶ skills-server (axum on :8080)
                                                                 ├─ GET  /healthz   open
                                                                 ├─ GET  /version   open (git SHA of the build)
                                                                 └─ POST /mcp       no app token check (MCP_AUTH=platform) → rmcp StreamableHttpService (JSON)
```

## Layout

| Path | What |
|---|---|
| `src/lib.rs` | `SkillServer` (MCP handler), `Refresher` (S3 or Blob refresh), `build_router` (routes and middleware) |
| `src/filter.rs` | `SkillFilter`: the `?skills=` filter that narrows which skills a request sees |
| `src/auth.rs` | `Auth` (`Bearer` or `Platform` mode), `BearerToken` (redacted in logs) and the `require_bearer` middleware on `/mcp` (bearer mode only) |
| `src/source.rs` | `S3Source` and `BlobSource`: download `skills.tar.gz` from S3 or Azure Blob Storage and unpack it safely under `/tmp` |
| `src/main.rs` | Reads env vars, picks the auth mode and the skills source, loads the catalog once, serves on `0.0.0.0:$PORT` |
| `tests/http.rs` | Integration test: random port, checks auth (bearer and platform mode), `skills/list` and `resources/read` |
| `tests/azure_host.rs` | Checks that `azure/host.json` runs the binary as an MCP custom handler on port 8080 |
| `skills/` | Skills to serve (sample: `hello`) |
| `azure/host.json` | Azure Functions host config: `mcp-custom-handler` profile, starts `skills-server`, proxies to port 8080 |
| `scripts/build.sh` | `build.sh aws\|azure [--no-skills]`: builds `dist/aws/` (arm64 `bootstrap`) or `dist/azure/` (x86-64 `skills-server`, `host.json`), plus `skills/` unless `--no-skills` |
| `scripts/deploy.sh` | `deploy.sh aws\|azure`: `build.sh` + `terraform apply` (+ zip upload with `az` on Azure), never uploads skills, then prints `/version` |
| `terraform/aws/` | Lambda, IAM role, Function URL with its permissions, log group, token, optional skills bucket |
| `terraform/azure/` | Resource group, Flex Consumption function app with Entra ID auth, host storage, Application Insights, optional skills storage account |

## Configuration (env vars)

| Var | Default | Meaning |
|---|---|---|
| `MCP_AUTH` | `bearer` | Who authenticates `/mcp`. `bearer` (also when unset or empty): the app checks `MCP_BEARER_TOKEN`. `platform`: the app checks no token, so a platform in front must authenticate (on Azure: Entra ID built-in auth). Any other value stops the server at startup. |
| `MCP_BEARER_TOKEN` | **required** unless `MCP_AUTH=platform` | Token that `/mcp` requires (`Authorization: Bearer …`). In bearer mode the server refuses to start without it. With `MCP_AUTH=platform` it must be unset or empty, otherwise the server refuses to start. |
| `SKILLS_DIR` | `./skills` | Bundled mode: skills root. It is `/var/task/skills` on Lambda and `/home/site/wwwroot/skills` on Azure. |
| `SKILLS_S3_URI` | unset | `s3://bucket/key` of a skills `.tar.gz`. When set, it replaces `SKILLS_DIR` (S3 mode). |
| `SKILLS_BLOB_URL` | unset | `https://<account>.blob.core.windows.net/<container>/<blob>` of a skills `.tar.gz`. When set, it replaces `SKILLS_DIR` (Blob mode). It authenticates with the function's managed identity, so it works only on Azure. A query string (SAS token) is refused. Set at most one of `SKILLS_S3_URI` and `SKILLS_BLOB_URL`. |
| `SKILLS_REFRESH_SECS` | `60` | S3 or Blob mode: minimum seconds between update checks. `0` means cold start only. |
| `SKILLS_REFRESH_WAIT_MS` | `300` | S3 or Blob mode: how long a request waits for a running update before it is served with the current skills. |
| `SKILLS_FETCH_TIMEOUT_SECS` | `5` | S3 mode: S3 connect/read timeout. Blob mode: timeout of a whole download. A whole refresh is capped at twice this. |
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

## Build

Prerequisites: [Nix](https://nixos.org/download/). `build.sh` runs inside `nix-shell` (`shell.nix`:
pinned nixpkgs with cargo-lambda, Zig and rustup; `rust-toolchain.toml` adds the arm64 and
x86-64 targets). The first argument selects the cloud.

```bash
./scripts/build.sh aws                 # → dist/aws/bootstrap (arm64) and dist/aws/skills/
./scripts/build.sh aws --no-skills     # → dist/aws/bootstrap only (S3 mode)
./scripts/build.sh azure               # → dist/azure/skills-server (x86-64), dist/azure/host.json and dist/azure/skills/
./scripts/build.sh azure --no-skills   # → no dist/azure/skills/ (Blob mode)
```

cargo-lambda cross-compiles with Zig against an old glibc. The Azure build reuses it, so the
binary should also run on the Azure Functions Linux workers. This is not verified yet (see
[Test the Azure deployment](#test-the-azure-deployment)). A missing or unknown cloud exits with
code `2` and prints the usage.

## Deploy to AWS

If you deployed before `terraform/` was split into `terraform/aws/` and `terraform/azure/`, move
your state first: see [Migrate to the split Terraform layout](#migrate-to-the-split-terraform-layout).

1. Look up the current **arm64 LWA layer version** in the
   [LWA README](https://github.com/awslabs/aws-lambda-web-adapter#readme). The ARN looks like
   `arn:aws:lambda:<region>:753240598075:layer:LambdaAdapterLayerArm64:<version>`. The version
   was `30` as of November 2026.
2. Configure and apply:

```bash
cp terraform/aws/terraform.tfvars.example terraform/aws/terraform.tfvars   # set region and lwa_layer_version
./scripts/build.sh aws
terraform -chdir=terraform/aws init
terraform -chdir=terraform/aws plan
terraform -chdir=terraform/aws apply
```

Afterwards, `./scripts/deploy.sh aws` builds and applies in one step: add `--no-skills` in S3
mode, and put any `terraform apply` arguments after it. It never uploads skills to S3.

Terraform zips `dist/aws/` with `archive_file`. `source_code_hash` makes any change to the
binary or the bundled skills redeploy the function.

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
./scripts/build.sh aws --no-skills
terraform -chdir=terraform/aws apply -var skills_source=s3
tar -czf - -C skills . | aws s3 cp - "$(terraform -chdir=terraform/aws output -raw skills_s3_uri)"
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

### Test the AWS deployment

```bash
export URL=$(terraform -chdir=terraform/aws output -raw mcp_endpoint)
export TOKEN=$(terraform -chdir=terraform/aws output -raw bearer_token)
call skills/list
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
curl -i "$(terraform -chdir=terraform/aws output -raw function_url)healthz"
curl "$(terraform -chdir=terraform/aws output -raw function_url)version"   # git SHA the binary was built from
```

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport, enter `$URL`, and add the header `Authorization: Bearer $TOKEN`.

### Use it from a project (`.mcp.json`)

To connect Claude Code (or any client that reads `.mcp.json`) to the AWS deployment, put this
file at the root of the project. Replace the URL with
`terraform -chdir=terraform/aws output -raw mcp_endpoint`, and change or remove `?skills=` to
choose which skills the project sees:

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
export SKILLS_MCP_TOKEN=$(terraform -chdir=terraform/aws output -raw bearer_token)
```

### Host allowlist

rmcp checks the `Host` header, and by default it accepts only loopback hosts. The Function URL
hostname exists only after the function is created, so referencing it from the function's own
env would be a dependency cycle. For that reason `allowed_hosts` defaults to `*`, and the bearer
token is the access control. To pin it after the first apply:

```bash
terraform -chdir=terraform/aws apply \
  -var "allowed_hosts=$(terraform -chdir=terraform/aws output -raw function_url | sed -E 's#https://([^/]+)/#\1#')"
```

### Rotate the token

```bash
terraform -chdir=terraform/aws apply -replace=random_password.bearer
```

### State

State is local (`terraform/aws/terraform.tfstate`) and contains the token. To share it, use the
commented-out S3 backend in `terraform/aws/versions.tf`. Commit `.terraform.lock.hcl` after your
first `terraform init`.

### Migrate to the split Terraform layout

The AWS root module moved from `terraform/` to `terraform/aws/`. Its resources did not change.
The local state path and the `dist_dir` default (now `../../dist/aws`) changed. An existing
deployment needs these steps once, in this order, from the repository root:

```bash
mv terraform/terraform.tfstate* terraform/aws/
mv terraform/terraform.tfvars terraform/aws/            # if you have one
mv terraform/.terraform.lock.hcl terraform/aws/         # if you have one
rm -rf terraform/.terraform terraform/build
terraform -chdir=terraform/aws init
./scripts/build.sh aws                                  # add --no-skills in S3 mode
terraform -chdir=terraform/aws plan
```

If your `terraform.tfvars` overrides `dist_dir`, make the path relative to `terraform/aws/`.
With the S3 backend, there is no local state, so skip the first `mv`.

The plan must not destroy or replace any resource. Expect at most an in-place update of the
Lambda function code, because the new binary also holds the Azure SDK.
<!-- TODO(owner): confirm the exact plan output on a real migrated deployment. -->

`.gitignore` still ignores `terraform/*.tfstate*` and `terraform/terraform.tfvars`. So state that
is not yet migrated, which holds the token, stays out of git.

## Deploy to Azure

The Azure deployment runs the binary as a custom handler on the Azure Functions Flex
Consumption plan. Microsoft Entra ID built-in authentication (App Service Authentication)
protects `/mcp`, so there is no bearer token. Self-hosted MCP servers on Azure Functions are a
public preview feature.

### Prerequisites

- An Azure subscription. The region must offer the Flex Consumption plan (default
  `northeurope`).
- `terraform` and the Azure CLI (`az`) on your `PATH`. Neither comes from `shell.nix`. Log in with
  `az login`.
- Rights to create resources and role assignments in the subscription. Terraform assigns storage
  roles to the function app's identity. Creating role assignments needs Owner or User Access
  Administrator.
- An existing Microsoft Entra app registration for the server. Terraform does not create it.
  - It must expose a scope, for example `user_impersonation`. The default scope is
    `api://<client_id>/user_impersonation`. Set `entra_scopes` if yours differs.
  - The server accepts tokens whose audience is `<client_id>` or `api://<client_id>`.
- A client ID for each MCP client. Entra ID has no Dynamic Client Registration, so each MCP client
  needs a pre-configured client ID. Pre-authorize these client IDs for the scope on the server's
  registration (*Expose an API*, *Authorized client applications*). This is the recommended
  setup. Without it, each user must consent.

### Configure and deploy

```bash
cp terraform/azure/terraform.tfvars.example terraform/azure/terraform.tfvars   # set the subscription and Entra IDs
az login
terraform -chdir=terraform/azure init
./scripts/deploy.sh azure
```

`terraform.tfvars` needs `subscription_id`, `entra_tenant_id`, `entra_client_id` (the server's
registration) and `entra_allowed_client_ids` (your MCP clients' client IDs, at least one). See
`terraform/azure/variables.tf` for the other variables, for example `location`, `name`,
`skills_source` and `instance_memory_mb`.

`./scripts/deploy.sh azure` runs these steps in order:

1. It builds `dist/azure/` with `./scripts/build.sh azure`.
2. It runs `terraform -chdir=terraform/azure apply`. Put any `terraform apply` arguments after
   `azure`, or after `--no-skills`.
3. It uploads the zip with `az functionapp deployment source config-zip`. It reads the
   `resource_group`, `function_app_name` and `package_zip` outputs.
4. It prints the live `/version`.

Terraform zips `dist/azure/` with `archive_file` into `terraform/azure/build/<name>.zip`. The
file mode is `0755`, so `skills-server` stays executable. Terraform does not upload the zip. A
plain `terraform apply` changes only the infrastructure. Use `./scripts/deploy.sh azure` to ship
a new binary or new bundled skills.

What gets created:
- a resource group named `name` (default `skills-server`)
- a host storage account (shared keys disabled, TLS 1.2) with a `deployment` container for the
  package. The function app's identity gets `Storage Blob Data Owner` on it.
- a Flex Consumption plan (`FC1`, Linux) and the function app `<name>-<random suffix>`: custom
  handler runtime `1.0`, 512 MB, system-assigned managed identity, HTTPS only, basic-auth
  publishing disabled
- App Service Authentication with Microsoft Entra ID, always on. `/mcp` without a valid token
  gets `401` from the platform. `/healthz` and `/version` are excluded and stay open. Only the
  client IDs in `entra_allowed_client_ids` can call the server.
- a Log Analytics workspace with 30-day retention and a workspace-based Application Insights
- the app settings `PORT=8080`, `MCP_AUTH=platform`, `MCP_ALLOWED_HOSTS`, `RUST_LOG` and
  `WEBSITE_AUTH_PRM_DEFAULT_WITH_SCOPES` (protected resource metadata with the scopes). Bundled
  mode adds `SKILLS_DIR=/home/site/wwwroot/skills`.

### Skills from Blob Storage

To change skills without redeploying, apply with `skills_source = "blob"`. Terraform then
creates a second storage account with blob versioning and a private `skills` container. It
grants the function's managed identity `Storage Blob Data Reader` on that container. It sets
`SKILLS_BLOB_URL`, `SKILLS_REFRESH_SECS` and `SKILLS_REFRESH_WAIT_MS`. Publish the skills after
the first apply. Until you do, cold starts fail because there is nothing to fetch.

The skills storage account disables shared keys, so upload with your Entra login
(`--auth-mode login`). The uploader needs `Storage Blob Data Contributor` on the container or the
account. Terraform does not grant it. The account name is the first label of the
`skills_blob_url` host.

```bash
./scripts/deploy.sh azure --no-skills -var skills_source=blob
ACCOUNT=$(terraform -chdir=terraform/azure output -raw skills_blob_url | sed -E 's#https://([^.]+)\..*#\1#')
tar -czf /tmp/skills.tar.gz -C skills .
az storage blob upload --auth-mode login --account-name "$ACCOUNT" \
  --container-name skills --name skills.tar.gz --file /tmp/skills.tar.gz --overwrite
```

Set `skills_source = "blob"` in `terraform/azure/terraform.tfvars` to keep Blob mode on later
deploys.

Updates reach the function as in [Skills from S3](#skills-from-s3): cold-start download to
`/tmp/skills`, request-driven conditional download (`If-None-Match`), bounded wait, failures
keep the old skills, and the same safe unpacking. The differences:
- The function reads the blob with its system-assigned managed identity. It holds no storage key
  or SAS token.
- A whole download times out after `SKILLS_FETCH_TIMEOUT_SECS`.
- **Rollback:** restore a previous version of the blob. The account keeps versions.

To publish from a separate skills repo, run the same upload in CI with an identity that has
`Storage Blob Data Contributor`.

### Test the Azure deployment

No Azure deployment has been tested yet. Run this checklist after the first deploy. Each step
also checks a platform detail that is not yet verified.

```bash
export URL=$(terraform -chdir=terraform/azure output -raw mcp_endpoint)
BASE=$(terraform -chdir=terraform/azure output -raw function_url)
curl -i "${BASE}healthz"   # 200 ok, no token needed
curl "${BASE}version"      # git SHA the binary was built from, no token needed
curl -i -X POST "$URL"     # 401 from Entra ID built-in auth
export TOKEN=<Entra access token for the entra_scopes output>
call skills/list           # 200, lists hello
call resources/read '"uri":"skill://hello/SKILL.md",' skill://hello/SKILL.md
```

<!-- TODO(owner): document how to get an access token for the curl tests, for example `az account get-access-token --scope <scope>`. That needs the Azure CLI client ID pre-authorized and listed in entra_allowed_client_ids. -->

Checklist:

1. `./scripts/deploy.sh azure` prints `live version: <git SHA>`. This shows that the binary
   starts: the zip kept the exec bit, glibc is compatible, and the platform keeps `PORT=8080`.
2. `/healthz` and `/version` answer without a token. This shows that `excluded_paths` works
   together with `Return401`.
3. `POST /mcp` without a token gets `401` from the platform.
4. With an Entra access token, `skills/list` answers `200`. In bundled mode it lists `hello`.
   This shows that `SKILLS_DIR=/home/site/wwwroot/skills` is right.
5. Blob mode: after the first upload, `skills/list` shows the uploaded skills. This shows that
   `/tmp` is writable and the managed identity can read the blob. Upload a changed tarball.
   After `SKILLS_REFRESH_SECS`, the change shows up in `skills/list`.
6. The `starting` log line and the warning
   `MCP_AUTH=platform: /mcp trusts the platform in front to authenticate` reach Application
   Insights. This shows that the custom handler's stdout is collected.

MCP Inspector: run `npx @modelcontextprotocol/inspector`, choose the *Streamable HTTP*
transport and enter `$URL`. Use its OAuth settings with an allowed client ID and the
`entra_scopes` scope.
<!-- TODO(owner): document the MCP Inspector client app registration (platform type, redirect URI) once tested. -->

### Connect an MCP client

- List the client's ID in `entra_allowed_client_ids`. Pre-authorize it on the server's
  registration (recommended).
- The client requests the scopes in the `entra_scopes` output (default
  `api://<entra_client_id>/user_impersonation`). The function app publishes them as protected
  resource metadata, so clients can discover them.
- For dev or test without pre-authorization, open `<function_url>.auth/login/aad` in a browser and
  sign in. This grants your user consent.
- `?skills=` works as on AWS (see [Filtering skills per client](#filtering-skills-per-client)).

<!-- TODO(owner): confirm whether Claude Code supports a pre-configured OAuth client ID for Entra ID. Until then there is no verified `.mcp.json` for the Azure deployment. -->

### Host allowlist on Azure

`allowed_hosts` defaults to `*` here too. The default hostname exists only after the function
app is created, and Entra ID is the access control.
<!-- TODO(owner): confirm which Host header the custom handler receives behind the Functions host, before you document pinning allowed_hosts to the function_url host. -->

### State on Azure

State is local (`terraform/azure/terraform.tfstate`). It holds no bearer token, but it holds
other sensitive values, such as the Application Insights connection string. To share it, use the
commented-out `azurerm` backend in `terraform/azure/versions.tf`.

## Filtering skills per client

Add `?skills=` to the endpoint URL to limit what a client sees: comma-separated globs matched
against skill names, with `!` to exclude, e.g. `$URL?skills=git-*,aws-*,!aws-legacy`. Skills that
don't match are left out of `skills/list` and `resources/list`, and reading them answers as if
they didn't exist. An invalid pattern returns `-32602`. This is a convenience, not access
control: anyone who can call `/mcp` can drop the parameter.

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
   - **bundled:** `./scripts/deploy.sh aws` or `./scripts/deploy.sh azure`. Bundled skills load
     once per cold start.
   - **S3:** upload the tarball (see [Skills from S3](#skills-from-s3)). Warm functions pick it up within
     `SKILLS_REFRESH_SECS`.
   - **Blob:** upload the tarball (see [Skills from Blob Storage](#skills-from-blob-storage)). Warm
     functions pick it up within `SKILLS_REFRESH_SECS`.
