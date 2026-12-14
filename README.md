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
  exposed through a Function URL. A static bearer token, an Entra ID access token, or both
  protect it (see [Entra ID](#entra-id)).

```
Client ──HTTPS──▶ Function URL (auth NONE, BUFFERED)
                    └─▶ LWA extension ──▶ bootstrap (axum on :8080)
                                            ├─ GET  /healthz   open
                                            ├─ GET  /version   open (git SHA of the build; with `Accept: application/json` also the loaded and pending archives)
                                            ├─ POST /mcp       Bearer token (static or Entra) → rmcp StreamableHttpService (JSON)
                                            ├─ GET  /bundle/{name}   open, needs a signed URL
                                            └─ /.well-known/oauth-*, /oauth/*   open, only with Entra configured
```

## Layout

| Path | What |
|---|---|
| `src/lib.rs` | `SkillServer` (MCP handler), `build_router` (routes, middleware, `/version`) |
| `src/refresh.rs` | `Refresher`: loads the archives at cold start and keeps them current; pending archives |
| `src/validate.rs` | The rules for serving several archives together: no shared skill, unique names, size |
| `src/keys.rs` | `NameKey`: names compared after NFKC and lowercasing; which skill set names `@name` can select |
| `src/filter.rs` | `?skills=` (`@skillset` and patterns) and `Visible`: which skills and files a request sees |
| `src/skillset.rs` | Parses the optional `skillset.yaml` that names, versions and narrows the skill set |
| `schemas/skillset.v1.schema.json` | JSON Schema of `skillset.yaml`, the source of truth for its format |
| `build.rs` | Generates the Rust types of `skillset.yaml` from its JSON Schema with typify |
| `src/catalog.rs` | `Skillset` (one loaded archive), `Snapshot` (all of them) and `Catalog`, which swaps snapshots whole |
| `src/auth.rs` | `BearerToken` (redacted in logs), `Auth` (static, Entra or both) and the `require_auth` middleware on `/mcp` |
| `src/entra.rs` | `EntraConfig` and Entra ID access-token validation against keys fetched lazily from the JWKS URL |
| `src/oauth.rs` | OAuth discovery metadata and the stateless authorize/token pass-through to Entra |
| `src/bundle.rs` | Signed `/bundle/{name}` URLs, the skill `tar.gz`, and the text that points the agent to them |
| `src/http.rs` | `base_url`: the public URL of the server, from the request headers |
| `src/source.rs` | `SkillSource` and `S3Source`: streams a skills tarball and unpacks it safely into a given directory |
| `src/main.rs` | Reads env vars, loads the catalog once, serves on `0.0.0.0:$PORT` |
| `tests/http.rs` | Integration test: random port, checks auth (static and Entra against a fake Entra server), `skills/list`, `resources/read`, several skill sets, `@skillset` and `/version` |
| `tests/bundle.rs` | Integration test of the signed bundle download and the `SKILL.md` block |
| `tests/usage_log.rs` | Integration test of the `skill used` log line, in its own binary so no other test hits the callsite |
| `tests/fixtures/skills/` | Test-only skills, with and without extra files |
| `tests/fixtures/entra/` | Test-only RSA keys (PEM and JWK) to sign and verify Entra tokens in tests |
| `skills/` | Skills to serve (sample: `hello`) |
| `scripts/build.sh` | `cargo lambda build --release --arm64` → `dist/` (`bootstrap`, and `skills/` unless `--no-skills`) |
| `scripts/deploy.sh` | `build.sh` + `terraform apply` (never uploads skills), then prints `/version` |
| `terraform/` | Lambda, IAM role, Function URL with its permissions, log group, token, optional skills bucket |
| `terraform/bootstrap/` | One-time setup for CI: GitHub OIDC provider and deploy role, optional GitLab OIDC provider and skills publish role |
| `site/` | GitHub Pages website (static, no build step), published by `.github/workflows/pages.yml` |

## Configuration (env vars)

| Var | Default | Meaning |
|---|---|---|
| `MCP_BEARER_TOKEN` | unset | Static token that `/mcp` accepts (`Authorization: Bearer …`). Set it, the four `ENTRA_*` vars, or both. With neither, the server refuses to start and names both options. |
| `ENTRA_TENANT_ID` | unset | Entra ID tenant GUID. The server derives the issuer, JWKS, authorize and token URLs from it. |
| `ENTRA_CLIENT_ID` | unset | Client ID (GUID) of the API app registration. Tokens must have it as `aud`. |
| `ENTRA_REQUIRED_ROLE` | unset | App role value that tokens must carry in `roles`, e.g. `Skills.Reader`. |
| `ENTRA_SCOPE` | unset | Scope advertised to clients, e.g. `api://<client id>/skills.read`. The server also advertises `offline_access`, so clients get a refresh token. |
| `BUNDLE_SIGNING_KEY` | required | HMAC key for the skill download URLs (see [Skills with files](#skills-with-files)). At least 32 bytes. Unset, empty or too short: the server refuses to start and names the variable. |
| `BUNDLE_URL_TTL_SECS` | `300` | Seconds a signed download URL stays valid. Must be above 0. |
| `SKILLS_DIR` | `./skills` | Bundled mode: skills root. It is `/var/task/skills` on Lambda. |
| `SKILLS_DIRS` | unset | Bundled mode with several skill sets: comma-separated skills roots, each with a `skillset.yaml` that names it. Not together with `SKILLS_DIR`. See [Several skill sets](#several-skill-sets). |
| `SKILLS_S3_URI` | unset | `s3://bucket/key` of a skills `.tar.gz`. When set, it replaces `SKILLS_DIR` (S3 mode). |
| `SKILLS_S3_URIS` | unset | S3 mode with several skill sets: comma-separated `s3://bucket/key` list (at most 16, no duplicates), one `.tar.gz` per skill set. Not together with `SKILLS_S3_URI` or `SKILLS_S3_PREFIX`. See [Several skill sets](#several-skill-sets). |
| `SKILLS_S3_PREFIX` | unset | S3 mode with several skill sets, listed by the server: every `s3://bucket/prefix/<name>.tar.gz` (at most 16) is one skill set, and the prefix is listed again on each refresh. Not together with `SKILLS_S3_URI` or `SKILLS_S3_URIS`. See [Skill sets found by prefix](#skill-sets-found-by-prefix). |
| `SKILLS_REFRESH_SECS` | `60` | S3 mode: minimum seconds between update checks. `0` means cold start only. |
| `SKILLS_REFRESH_WAIT_MS` | `300` | S3 mode: how long a request waits for a running update before it is served with the current skills. |
| `SKILLS_FETCH_TIMEOUT_SECS` | `5` | S3 mode: S3 connect/read timeout. A whole refresh is capped at twice this. |
| `SKILLS_START_TIMEOUT_SECS` | `8` | S3 mode: how long a cold start waits for the tarballs. Keep it below the Lambda timeout: Terraform sets it to `timeout` - 2. See [Skills from S3](#skills-from-s3). |
| `SKILLS_MAX_MB` | 30% of memory | S3 mode: most MB of files all skills tarballs together may unpack to. Unset, it is 30% of `AWS_LAMBDA_FUNCTION_MEMORY_SIZE` (76 at 256 MB), or no limit outside Lambda. Must be above 0. See [Skill set size](#skill-set-size). |
| `PORT` | `8080` | Listen port. |
| `MCP_ALLOWED_HOSTS` | loopback | `Host` header allowlist used by rmcp against DNS rebinding. Unset means `localhost`/`127.0.0.1`/`::1`, `*` means any host, or give a comma-separated list. |
| `RUST_LOG` | `info,rmcp=warn` | Log filter. Logs are JSON on stdout. |

Set all four `ENTRA_*` vars or none. With only some set, the server refuses to start and names
the missing ones.

## Local development

Prerequisites: [Nix](https://nixos.org/download/). Enter the pinned toolchain with `nix-shell`, or run
`direnv allow` once so `.envrc` loads it on `cd`. Outside nix, macOS fails to link the tests (`-liconv`).

```bash
nix-shell                        # skip with direnv
./scripts/check.sh               # fmt, clippy, tests
./scripts/check-full.sh          # + cargo machete, cargo deny, terraform checks

export TOKEN=dev-token
export BUNDLE_SIGNING_KEY=dev-signing-key-0123456789abcdefghij   # at least 32 bytes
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
curl -s -o /dev/null -w '%{http_code}\n' -X POST localhost:8080/mcp -H 'Authorization: Bearer wrong'   # 401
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

1. The **arm64 LWA layer version** comes from the `lwa_layer_version` default in
   `terraform/variables.tf`. Renovate opens a pull request when the
   [LWA README](https://github.com/awslabs/aws-lambda-web-adapter#readme) lists a newer
   `arn:aws:lambda:<region>:753240598075:layer:LambdaAdapterLayerArm64:<version>`.
   Set `lwa_layer_version` in `terraform.tfvars` only to pin another version.
2. Configure and apply:

```bash
cd terraform
cp terraform.tfvars.example terraform.tfvars   # set region
terraform init -backend-config=s3.tfbackend   # see State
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
- a random 48-character signing key, passed as `BUNDLE_SIGNING_KEY`, and `bundle_url_ttl_secs`
  (default `300`) as `BUNDLE_URL_TTL_SECS`
- the `ENTRA_*` env vars, only for the `entra_*` variables you set (see [Entra ID](#entra-id))

### Deploy from GitHub Actions

`.github/workflows/deploy.yml` runs `scripts/deploy.sh --no-skills` for every push to `main`, or
when you start it by hand. The job waits for approval. It then gets short-lived AWS credentials
through OIDC, so GitHub stores no AWS keys. It deploys in S3 mode to `eu-west-1`.

Set it up before the first run:

1. In GitHub, create the environment `production`. Add a required reviewer, and allow deployments
   only from `main`. The workflow does not ask for approval without the required reviewer.
2. Deploy the main module once from your workstation (see [Deploy](#deploy)), with
   `skills_source = "s3"`. The deploy role updates resources. It does not create them.
3. Create the OIDC provider and the deploy role with admin credentials:

   ```bash
   cd terraform/bootstrap
   cp terraform.tfvars.example terraform.tfvars   # set the subject prefix and the state bucket
   terraform init -backend-config=../s3.tfbackend
   terraform apply
   ```

   An AWS account holds one OIDC provider per URL. If it already has the GitHub provider, import
   it before you apply:
   `terraform import aws_iam_openid_connect_provider.github <provider ARN>`.

4. Set these variables in the `production` environment:

| Variable | Value |
|---|---|
| `AWS_DEPLOY_ROLE_ARN` | `terraform -chdir=terraform/bootstrap output -raw deploy_role_arn` |
| `TF_STATE_BUCKET`, `TF_STATE_REGION` | Same values as in `terraform/s3.tfbackend` |
| `SKILLS_BUCKET` | `skills_bucket`; leave unset for the default name |
| `SKILLS_KEYS` | `skills_keys` as a JSON list, e.g. `["backend.tar.gz","ops.tar.gz"]`; leave unset for the single `skills.tar.gz` |
| `ENTRA_TENANT_ID`, `ENTRA_CLIENT_ID`, `ENTRA_REQUIRED_ROLE`, `ENTRA_SCOPE` | The `entra_*` Terraform variables |

The deploy role cannot change IAM, change the skills bucket, or create and delete resources. A
deploy that needs this fails with `AccessDenied`. Run `./scripts/deploy.sh --no-skills` from your
workstation instead. The role can read the Terraform state, which contains the bearer token and
the bundle signing key.

### Skills from S3

To change skills without redeploying, apply with `skills_source = "s3"`. Terraform then creates
a private bucket with versioning, grants the function `s3:GetObject` on the tarball, and sets
`SKILLS_S3_URI`. Publish the skills after the first apply. Until you do, cold starts fail
because there is nothing to fetch.

```bash
./scripts/build.sh --no-skills
terraform -chdir=terraform apply -var skills_source=s3
tar -czf skills.tar.gz -C skills . && aws s3 cp skills.tar.gz "$(terraform -chdir=terraform output -raw skills_s3_uri)"
rm -f skills.tar.gz
```

How updates reach the function:
- **Cold start:** the function streams the tarball from S3 and unpacks it to
  `/tmp/skills`. The catalog is held in memory. A tarball that is not loaded within
  `SKILLS_START_TIMEOUT_SECS` counts as not fetched. If a large tarball needs longer, raise the
  Terraform variable `timeout`.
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
  serving. The next check is one interval later. With several tarballs, see
  [Several skill sets](#several-skill-sets).
- **Unpacking:** only regular files and the directories that hold them are extracted. Symlinks, hardlinks and paths
  that escape the root are skipped.
- **Size limit:** a tarball whose files add up to more than `SKILLS_MAX_MB` is refused. On a warm
  instance the old skills keep serving and the refusal is logged as `skills refresh failed`. At
  cold start with one tarball the function does not start. With several, the tarball is left
  pending, like one that cannot be fetched. See [Skill set size](#skill-set-size).
- **Rollback:** restore a previous version of the object in S3. The bucket keeps versions.

#### Skill set size

The catalog holds every skill file in memory. A refresh builds the new catalog while the old one
still serves, so for a moment memory holds both. Measured with rmcp 3.13:

| Skill set | Files | Catalog in memory | Peak during a refresh |
|---|---|---|---|
| 1,000 skills of 25 KB | 25 MB | 32 MB | 63 MB |
| 100 skills of 1 MB | 100 MB | 98 MB | 195 MB |

The server, the runtime and the Lambda Web Adapter add about 40 MB. So the peak is about
2.6 × the file size + 40 MB. The default `SKILLS_MAX_MB` (30% of memory) keeps that peak under
`memory_size`: 256 MB gives 76, and 1024 MB gives 307.

If a publish is refused, raise `memory_size`. The limit follows it. Set `skills_max_mb` only to
override the 30% rule. rmcp also skips any single skill over 16 MB or 512 files.

The tarball is unpacked straight from the S3 stream, so `/tmp` holds only the old and the new
tree during a refresh: about 2 × the limit. Terraform sets the function's ephemeral storage to
`max(512, 2 × limit + 64)` MB (capped at Lambda's 10240 MB), so the limit always fits.

To publish from a separate skills repo, run the same upload in CI. For example, in GitHub
Actions, with credentials allowed to `s3:PutObject`:

```yaml
- run: tar -czf skills.tar.gz -C skills . && aws s3 cp skills.tar.gz "$SKILLS_S3_URI"
```

Do not stream `tar` into `aws s3 cp`: if `tar` fails midway, a truncated tarball can replace the
good one.

#### Publish from GitLab

`terraform/bootstrap/` can create the AWS side for a gitlab.com project: the OIDC provider and the
role `gitlab-skills-s3-upload`. Only the `main` branch of the project can use the role. It can only
write `skills.tar.gz` in the skills bucket, or, with `skills_prefix` set in `terraform/bootstrap`
too, put, delete and list the tarballs under that prefix. Protect `main` in GitLab, because
everyone who can push to it can publish skills.

1. Do the [bootstrap setup](#deploy-from-github-actions), and set `gitlab_project` in
   `terraform/bootstrap/terraform.tfvars`.
2. If the provider or the role already exists, import it before you apply. Run in
   `terraform/bootstrap/`:

   ```bash
   terraform import 'aws_iam_openid_connect_provider.gitlab[0]' <provider ARN>
   terraform import 'aws_iam_role.gitlab_publish[0]' gitlab-skills-s3-upload
   terraform import 'aws_iam_role_policy.gitlab_publish[0]' gitlab-skills-s3-upload:skills-upload
   ```

3. Run `terraform plan`. After an import, continue only if it destroys and replaces nothing. Then
   run `terraform apply`.
4. In GitLab, set the CI/CD variables `AWS_ROLE_ARN` (output `gitlab_publish_role_arn`),
   `AWS_DEFAULT_REGION` and `S3_BUCKET`.
5. Add the job:

```yaml
skills:s3:
  stage: deploy
  image: alpine:3.22
  id_tokens:
    AWS_ID_TOKEN:
      aud: sts.amazonaws.com
  variables:
    AWS_WEB_IDENTITY_TOKEN_FILE: "$CI_PROJECT_DIR/.aws-id-token"
  before_script:
    - apk add --no-cache aws-cli
  script:
    - printf '%s' "$AWS_ID_TOKEN" > "$AWS_WEB_IDENTITY_TOKEN_FILE"
    - tar -czf skills.tar.gz -C skills .
    - aws s3 cp skills.tar.gz "s3://$S3_BUCKET/skills.tar.gz"
  rules:
    - if: '$CI_COMMIT_BRANCH == "main"'
```

With [skill sets found by prefix](#skill-sets-found-by-prefix), the script builds one tarball per
folder under `skillsets/` and syncs them. `--delete` removes the tarball of a folder that is gone,
which removes that skill set from the server:

```yaml
  script:
    - printf '%s' "$AWS_ID_TOKEN" > "$AWS_WEB_IDENTITY_TOKEN_FILE"
    - mkdir out
    - for dir in skillsets/*/; do name=$(basename "$dir"); tar -czf "out/$name.tar.gz" -C "$dir" .; done
    - aws s3 sync out/ "s3://$S3_BUCKET/skillsets/" --delete --exclude '*' --include '*.tar.gz'
```

`terraform destroy` in `terraform/bootstrap/` also removes the GitLab provider and role.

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

Add `?skills=` to the endpoint URL to choose what a client sees. Without it, a client sees every
skill. With it, the value is a comma-separated list of tokens, and each one adds to what is seen:

| Token | Adds |
|---|---|
| `@lab` | every skill of the skill set `lab` (exact name, case-insensitive, no patterns) |
| `simplify` | the skill `simplify`, from whichever skill set has it |
| `git-*` | every skill whose name matches the glob, from all skill sets |
| `!aws-legacy`, `!@old` | removes a skill, a glob or a whole skill set from the result |

What a client sees is the union of the adding tokens minus everything a `!` token matches. `!`
applies last, so the order of the tokens does not matter. If a request has only `!` tokens, it
starts from every skill.

| `?skills=` | Skills seen |
|---|---|
| (none) | every skill |
| `@lab,simplify,glab` | the `lab` skill set, plus `simplify` and `glab` |
| `git-*,aws-*,!aws-legacy` | `git-*` and `aws-*`, without `aws-legacy` |
| `@backend,!git-old` | all skills of `backend` minus the skill `git-old` |
| `!@legacy` | every skill except those of the `legacy` skill set |

To take a skill set and leave one skill out, add the set and subtract the skill:
`?skills=@backend,!git-old` is every skill of `backend` except `git-old`. The `!` token removes
`git-old` from the result wherever it comes from, and it works the same for a glob
(`@backend,!git-*`) or a skill set (`@backend,@ops,!@ops` is just `backend`).

Skills that are not chosen are left out of `skills/list` and `resources/list`, and reading them
answers as if they didn't exist. A request only chooses among what the server serves: skills a
[skill set manifest](#skill-set-manifest) leaves out stay out.

Errors are `-32602`: an invalid glob (or an empty `!`), an unknown or not yet loaded skill set
(the message lists the loaded skill sets and how many archives are pending), and a pattern after
`@`. A glob or a plain skill name (no `* ? [ ] { } \`) that matches no loaded skill is not an
error: it matches nothing, and a plain name is logged as a warning on the server, so a renamed
skill or a pending archive does not break the other skills. This is a convenience, not access
control: anyone with the token can drop the parameter.

> **Changed:** `@backend,git-*` used to mean `git-*` inside `backend`. A glob now adds, so it
> means all of `backend` plus `git-*` from every skill set. Use `@backend,!git-old` to subtract.

### Skill set manifest

The skills root (the `skills/` folder, or the root of the S3 tarball) is one skill set. An
optional `skillset.yaml` next to the skill folders names it, versions it and can narrow which
of its skills are served. Start the file with the `yaml-language-server` comment, so editors
validate and complete it against the schema:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/tmnd1991/serverless-skills/main/schemas/skillset.v1.schema.json
manifestVersion: 1      # format of this file; the server reads only 1
name: backend           # required, non-empty
version: 2026.12.12     # required, non-empty free text
skills:                 # optional; omit it to serve every skill in the root
  - git-*
  - aws-*
  - "!aws-legacy"
```

- The JSON Schema [`schemas/skillset.v1.schema.json`](schemas/skillset.v1.schema.json) defines
  the format. It is published at `https://raw.githubusercontent.com/tmnd1991/serverless-skills/main/schemas/skillset.v1.schema.json`. Validate manifests against it in CI too. The
  server generates its types from it at build time (`build.rs`), so both apply the same rules.
- `skills` uses the same globs as `?skills=`, one per list item, with `!` to exclude. Skills
  outside the skill set are served as if they did not exist. A client's `?skills=` can only choose
  among the skills the skill set serves.
- Without `skillset.yaml`, every skill in the root is served.
- `name` identifies the skill set when [several are served](#several-skill-sets); `version` is
  reported by `/version` and the logs.
- A skill set without any skill, such as an empty root or a `skills` list that matches nothing,
  is refused like an invalid manifest.
- Versions compare as text: `1.10.0` sorts before `1.9.0`. Use sortable versions, for example
  zero-padded numbers or dates.
- An invalid manifest is refused: unknown fields, a `manifestVersion` other than `1`, a blank
  `name` or `version`, `skills: []`, a blank pattern in `skills`, or an invalid glob. The schema checks all of these except
  the glob syntax. The error names the field, for example `manifestVersion: invalid value`. At cold start the function does not
  start. On a refresh the old skills and skill set keep serving, and the error is logged as
  `skills refresh failed`.
- Like `?skills=`, the skill set is not access control.

### Several skill sets

To serve several skill sets from one server, give each its own archive: set `SKILLS_S3_URIS`
(Terraform: `skills_keys`), or `SKILLS_DIRS` in bundled mode. Each archive is one skill set. Each
needs a `skillset.yaml`, because the manifest `name` is what tells the sets apart. The single
`SKILLS_S3_URI` and `SKILLS_DIR` work as before, with or without a manifest.

```bash
terraform -chdir=terraform apply -var skills_source=s3 -var 'skills_keys=["backend.tar.gz","ops.tar.gz"]'
terraform -chdir=terraform output -json skills_s3_uris   # one upload target per skill set
tar -czf - -C backend-skills . | aws s3 cp - s3://<bucket>/backend.tar.gz
```

With `SKILLS_REFRESH_SECS=0` no archive is retried, so the function refuses to start if any
archive is pending.

#### Skill sets found by prefix

With `skills_keys`, a new skill set means a change in Terraform, in the upload role and in the
publisher. With `skills_prefix` the server finds them itself: every `<prefix><name>.tar.gz`
directly under the prefix is one skill set. Set the same prefix in both Terraform roots:

```bash
terraform -chdir=terraform apply -var skills_source=s3 -var skills_prefix=skillsets/
terraform -chdir=terraform/bootstrap apply -var skills_prefix=skillsets/   # GitLab role, see Publish from GitLab
terraform -chdir=terraform output -raw skills_s3_prefix   # s3://<bucket>/skillsets/
```

Terraform sets `SKILLS_S3_PREFIX` and grants the function `s3:GetObject` under the prefix and
`s3:ListBucket` for exactly that prefix. The rules above all apply. In addition:

- **Listing:** the server lists the prefix at cold start and before each refresh. Other objects,
  and tarballs in sub-folders, are ignored. Name each tarball after its skill set; the manifest
  name is still what identifies it.
- **New tarball:** admitted at the next refresh like a pending archive. If it clashes, it stays
  pending and never evicts a served skill.
- **Deleted tarball:** its skill set is no longer served from the next refresh on. Restore the
  object version to bring it back.
- **Listing problems:** at cold start, a listing that fails, is empty or holds more than 16
  tarballs stops the start. On a refresh it keeps the current skill sets and logs a warning.
- **`/version`:** slots are numbered in key order at cold start; a tarball added later gets the
  next number, and numbers are not reused until the next cold start.

The rules, checked at cold start and on every refresh:

- **No skill in two archives.** After each manifest has filtered its archive, a skill name may
  be served by one archive only. A skill may stay in a tarball if its manifest filters it out
  (`"!git-commit"`). Names are compared after Unicode NFKC and lowercasing, so `Git-Commit` and
  `git-commit` collide: bundles unpack to `.tmp-skills/skills/<name>`, which may be
  case-insensitive. A skill directory inside the directory of another archive's skill is refused
  too. Two skills with the same name inside one archive are refused in every mode.
- **Skill set names are unique** (also by case), and in this mode may not contain whitespace or
  any of `, ! @ * ? [ ] { } \`, so clients can select them exactly.
- **A skill set must have at least one skill** after its manifest has filtered it.
- **`SKILLS_MAX_MB` is a total** over all tarballs. Raise `memory_size` when you add archives.
- The error lists every problem, sorted, up to 20, and names the archives. For a skill served
  twice it also gives the `skillset.yaml` line that fixes it, for example
  `skill "git-commit" is in more than one skillset: skillset "backend" (s3://acme/backend.tar.gz), skillset "ops" (s3://acme/ops.tar.gz). Filter it out of all but one with "!git-commit" in skillset.yaml`.

What happens when:

- **Cold start:** all archives are fetched and loaded in parallel. An archive that cannot be
  fetched or unpacked (key missing, S3 error, timeout, corrupt tarball, over its share of the
  size limit) is left **pending**. The function starts with the others and retries the pending
  one at each refresh. If no archive can be fetched, the function does not start, as with one
  archive. An archive that unpacks but is invalid (bad or missing manifest, no skills, a
  duplicate inside it), archives that overlap, or archives over the size limit together stop
  the start.
- **Refresh:** each archive is checked with its own `ETag`. New versions of served archives
  apply together, and only if the result is valid. If not, nothing changes and the old skills
  keep serving. A pending archive that appears is added if it fits with what is served. If
  it overlaps, it stays pending and is retried each interval: served skills are never evicted.
  A rejected version is not remembered, so it is fetched again.
- **Moving a skill** from one archive to another works in either publish order. If the
  receiving archive is published first, it waits as pending (or keeps its old version) until the
  other one has dropped the skill.
- **Atomic swap:** a refresh builds the whole next state, then swaps it in once. A request
  sees one state from start to end. Each version is unpacked to its own directory under
  `/tmp/skills`, removed when the last request that uses it is done.
- **`/version`:** `curl -H 'Accept: application/json' "$URL/version"` returns the build SHA and
  one entry per archive: `loaded` with skill set name, version, ETag and skill count, or
  `pending`. It never shows the archive's location or an error text. Those are in the logs
  (`skill archive not loaded yet`, `skills refresh failed`).

Clients select skill sets with `?skills=@<skillset>`, see [Filtering skills per
client](#filtering-skills-per-client).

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

### Skills with files

A skill can ship scripts and other files next to `SKILL.md`. MCP clients do not write resources
to disk, so the server hands the agent a download link:

1. The agent reads `skill://<name>/SKILL.md` through `/mcp`, with its usual login.
2. If the skill has other files, the server appends a fixed block to the text. It tells the agent
   to read `bundle://<name>`. That resource holds one `curl` and `tar` command with a
   signed URL, `GET /bundle/<name>?exp=<unix>&sig=<hmac>`. The `SKILL.md` text stays the same on
   every read, because clients check its size and digest against `skills/get`.
3. The agent runs the command. The files land in `.tmp-skills/skills/<name>/` in the project. The
   block also tells the agent to add `.tmp-skills/` to `.gitignore`.

The URL carries its own signature, so the download needs no token and no second login. It is valid
for `BUNDLE_URL_TTL_SECS` seconds and for one skill. After that the route answers `403`; the agent
reads `bundle://<name>` again for a new link. The archive keeps the permission bits of the files in the
skills folder. Re-extracting overwrites files but does not delete files removed from the skill.

A bundle over 4.5 MB (compressed) cannot be downloaded, because a Function URL response is capped
at 6 MB and base64 makes the file a third larger. The server logs `skill bundle too large to
download` when it loads such a skill. The skill is still served, but its `SKILL.md` gets no link. It
tells the agent not to download the files, and to read a small one as a `skill://<name>/<path>`
resource.

Only skills directly under the skills root get a link. A skill in a subfolder
(`skills/<group>/<name>/`) does not.

To avoid a permission prompt for every skill, allow the command once in `.claude/settings.json`:

```json
{
  "permissions": {
    "allow": [
      "Bash(curl -fsSL --create-dirs -o .tmp-skills/*)",
      "Bash(tar -xzf .tmp-skills/*)"
    ]
  }
}
```

The `curl` rule does not limit the host or the other arguments. It lets the agent call any URL
without a prompt. Skip it if the agent handles untrusted content.

<!-- TODO(owner): verify in Claude Code that these rules match the compound `&&` command (plan T10). -->

Rotate the key with `terraform apply -replace=random_password.bundle_key`. Every URL issued
before that stops working.

### Entra ID

`/mcp` can also accept Entra ID access tokens. Users then log in from the MCP client, and only
users who hold a configured app role get in. The static token keeps working when it is set.

MCP clients cannot log in to Entra directly, so the server advertises itself as the OAuth
authorization server and forwards the login to Entra without the `resource` parameter. See
[ADR 0001](docs/documents/architecture/adr/0001-entra-id-auth-via-oauth-pass-through.md) and the
facts in [docs/facts/entra-id/](docs/facts/entra-id/README.md) and
[docs/facts/claude-code/](docs/facts/claude-code/README.md).

```mermaid
sequenceDiagram
    participant C as Claude Code
    participant S as skills-server
    participant E as Entra ID
    C->>S: POST /mcp (no token)
    S-->>C: 401, resource_metadata=<base>/.well-known/oauth-protected-resource/mcp
    C->>S: GET /.well-known/oauth-protected-resource/mcp
    C->>S: GET /.well-known/oauth-authorization-server
    C->>S: GET /oauth/authorize?...&resource=...
    S-->>C: 302 to Entra authorize URL, without resource
    C->>E: user logs in (browser)
    E-->>C: code on http://localhost:33418/callback
    C->>S: POST /oauth/token (code, resource)
    S->>E: same form, without resource
    E-->>S: access token
    S-->>C: Entra status, Content-Type and body
    C->>S: POST /mcp, Bearer <access token>
    S->>E: GET JWKS (first Entra token only, then cached)
    S-->>C: 200
```

#### Register the apps in Entra

Create the app registrations by hand. Terraform does not manage them. The steps below follow the
setup verified with Claude Code 2.1.332
([fact](docs/facts/entra-id/entra-login-works-through-resource-stripping-pass-through.md)).

1. Register the **API** app (single tenant). Its client ID is `ENTRA_CLIENT_ID`.
2. In its manifest, set `requestedAccessTokenVersion` to `2`. The server accepts only v2 tokens.
3. Under *Expose an API*, set the App ID URI `api://<api client id>` and add a scope, e.g.
   `skills.read`. `api://<api client id>/skills.read` is `ENTRA_SCOPE`.
4. Under *App roles*, add a role for users, e.g. `Skills.Reader`. This value is
   `ENTRA_REQUIRED_ROLE`. The role value must differ from the scope value, ignoring case: `Skills.Read` next to scope `skills.read` fails with "It contains duplicate value"
   ([fact](docs/facts/entra-id/entra-app-role-value-cannot-equal-scope-value.md)).
5. In *Enterprise applications*, open the API app and assign the role to each user or group that
   may use the skills. Users without the role get `403`.
6. Register the **client** app as a public client with the redirect URI
   `http://localhost:33418/callback`. Its client ID goes into the MCP client configuration.
   The verified setup uses a client app separate from the API app.
   <!-- TODO(owner): confirm whether the client app must be granted the API scope under API permissions; no fact records it. -->
7. For GitHub Copilot, also add the redirect URI `http://127.0.0.1/` to the client app. Copilot
   uses `http://127.0.0.1:<random port>/`, and Entra ignores the port of loopback redirect URIs
   ([fact](docs/facts/entra-id/entra-ignores-port-of-127-0-0-1-loopback-redirect-uri.md)).
   The portal can reject `http` loopback URIs, so use the Azure CLI. The flag replaces the whole
   list, so pass every redirect URI:

   ```bash
   az login --tenant <tenant id>
   az ad app update --id <client app id> \
     --public-client-redirect-uris "http://localhost:33418/callback" "http://127.0.0.1/"
   az ad app show --id <client app id> --query publicClient.redirectUris
   ```

   Without this entry, Copilot fails with `AADSTS50011: The redirect URI 'http://127.0.0.1:<port>/' ... does not match the redirect URIs configured for the application`.

#### Configure the server

Set the four `entra_*` Terraform variables (all or none), then apply:

```hcl
entra_tenant_id     = "<tenant id>"
entra_client_id     = "<api client id>"
entra_required_role = "Skills.Reader"
entra_scope         = "api://<api client id>/skills.read"
```

Terraform still generates the static token and sets `MCP_BEARER_TOKEN`. Locally, set the
`ENTRA_*` env vars instead.

#### Connect Claude Code

Add the server with the client app ID and the callback port of the redirect URI:

```bash
claude mcp add --transport http --client-id <client app id> --callback-port 33418 skills "$URL"
```

Or, in `.mcp.json`, without a token header. A `?skills=` filter on the URL still works
([fact](docs/facts/claude-code/claude-code-mcp-json-oauth-block-completes-entra-login.md)).
Claude Code reads `oauth`. VS Code GitHub Copilot also reads `oauth`, but marks it deprecated and
suggests `oauthClientId` and `auth.redirectPort`
([fact](docs/facts/github-copilot/copilot-mcp-json-deprecates-oauth-block.md)). Set both, so one
file works in both clients:

```json
{
  "mcpServers": {
    "skills": {
      "type": "http",
      "url": "https://<url-id>.lambda-url.<region>.on.aws/mcp",
      "oauth": {
        "clientId": "<client app id>",
        "callbackPort": 33418
      },
      "oauthClientId": "<client app id>",
      "auth": {
        "redirectPort": 33418
      }
    }
  }
}
```

Claude Code opens the browser for the Entra login on first use. After a failed login attempt,
it can keep the old OAuth endpoints for the same server name. Re-add the server under a new name
to test metadata changes
([fact](docs/facts/claude-code/claude-code-caches-oauth-endpoints-per-server-name.md)).

The metadata lists `offline_access`, so the client gets a refresh token and renews the access
token without a browser login
([fact](docs/facts/entra-id/entra-issues-refresh-token-only-with-offline-access.md)).
A client logged in before the server advertised `offline_access` holds no refresh token: it logs
in once more when its access token expires. A Conditional Access sign-in frequency policy can
still force a new login; the server cannot change that.

How `/mcp` checks a token:
- A token equal to the static token (constant-time compare) passes.
- Otherwise the token must be an RS256 JWT signed by a key from the tenant JWKS, with exact
  `iss` and `aud`, valid `exp` and `nbf` (60 s leeway), and the required role in `roles`.
- No token or an invalid token gives `401`. With Entra configured, `WWW-Authenticate` adds
  `resource_metadata="<base>/.well-known/oauth-protected-resource/mcp"`.
- A valid token without the role gives `403` with `error="insufficient_scope"`.
- Behind the Function URL, clients receive `WWW-Authenticate` as
  `x-amzn-Remapped-www-authenticate`. They discover the login through the `/.well-known` routes
  instead. Read that header when you debug a `401` or `403` with `curl`
  ([fact](docs/facts/aws-lambda/function-url-remaps-www-authenticate-header.md)).
- If the JWKS cannot be fetched, the answer is `503` and a warning is logged.
- `<base>` is `X-Forwarded-Proto` (default `http`) plus `://` plus the `Host` header.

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

### Usage logs

Each skill fetch logs one `skill used` line: a `skills/get` call, or a `resources/read` of a
`SKILL.md`. Listing skills and reading a skill's other files log nothing. Fields, under `fields`:

| Field | Value |
|---|---|
| `method` | `skills/get` or `resources/read` |
| `skill`, `uri` | Skill name and `SKILL.md` URI |
| `auth` | `static` or `entra` |
| `oid`, `user` | Entra only: the `oid` and `preferred_username` claims. `user` is usually an email, so the log group holds personal data. |

Count fetches per user and skill with CloudWatch Logs Insights on `/aws/lambda/<function_name>`:

```
filter fields.message = "skill used"
| stats count(*) as uses by fields.skill, fields.user, fields.auth
| sort uses desc
```

### State

State is in S3 and contains the token and the bundle signing key: `skills-server/terraform.tfstate`, encrypted and locked.
This module does not manage the bucket. Before the first `terraform init`, create a private,
versioned bucket, restrict read access to it, and copy `terraform/s3.tfbackend.example` to
`terraform/s3.tfbackend` with its name and region. Git ignores `s3.tfbackend`. The lock file `terraform/.terraform.lock.hcl` is committed. After changing a provider version,
run `terraform -chdir=terraform providers lock -platform=linux_amd64 -platform=linux_arm64 -platform=darwin_arm64 -platform=darwin_amd64`
and commit the result.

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
